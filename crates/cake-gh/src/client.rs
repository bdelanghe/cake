//! A blocking client for `cake serve pr --github <where>`. Transports include:
//! - `unix:/path/to/github.sock`: HTTP directly to the cake hub over its Unix socket.
//! - `--github gh`: real GitHub through the GitHub CLI (`gh api`). gh reads its own token from its
//!   keyring at run time (or the caller's `GH_TOKEN`), unless the [`Client`] was given one.
//! - `--github http://127.0.0.1:PORT`: plain HTTP/1.1 to a LOOPBACK fakehub; any other URL is
//!   refused before a socket is opened. When the loopback URL is a cake hub's TCP listener, which
//!   refuses a request without its key, name the key: `CAKE_HUB_KEY_FILE` (the hub's `hub.key`,
//!   read again for each request, since the hub writes a new one at each start) or `CAKE_HUB_KEY`
//!   (the key itself). It is sent as `X-Cake-Hub-Key`, to loopback alone; with neither set no
//!   such header is sent.
//!
//! A token belongs to one [`Client`], never to the process: two clients may act as two accounts.
//! It is sent to github.com alone ([`TOKEN_HOST`]): gh gets it as its `GH_TOKEN`, in its
//! environment only (never an argument, never the body), with `--hostname github.com` and
//! `GH_HOST=github.com` whatever the caller's `GH_HOST` says, and without the caller's
//! `GITHUB_TOKEN` or enterprise tokens beside it. A request path that is a URL of its own is
//! refused, and a loopback fakehub is never given a token. Every gh runs by its pinned absolute
//! path (`cake_core::pinned_tools::gh`), never one found by name, with the caller's environment
//! cleared and only `gh_env` (plus the token's `GH_TOKEN`) given; `CAKE_GH` (a stand-in gh) is
//! honoured only by a test build, and only by a client without a token. gh's exit status is
//! checked: a gh that failed is an error whatever its output looks like (gh exits 1 for a 4xx or
//! 5xx answer, which stays an answer). Without a token gh
//! decides who it is, and which host it asks, except for the repository read ([`repository`],
//! [`default_branch`]) that guards a push to github.com: that one is always asked of github.com.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Result, bail};
use serde_json::Value;

use crate::{Request, substitute, substitute_path};

/// The oldest `X-Cake-Stale` (Unix seconds) an answer to this process carried: `cake hub proxy`
/// gave a kept copy in place of a refusal (its rate limit, or the reserve). 0 while none has.
static STALE_SINCE: AtomicU64 = AtomicU64::new(0);

/// When the oldest stale answer this process got was fetched from GitHub (Unix seconds), if one
/// came: what it read is that old, at worst.
pub fn stale_since() -> Option<u64> {
    let s = STALE_SINCE.load(Ordering::Relaxed);
    (s != 0).then_some(s)
}

/// Record the hub's stale timestamp and report whether the answer was stale.
fn note_stale(head: &str) -> bool {
    let at = head.lines().find_map(|l| {
        let (name, value) = l.split_once(':')?;
        if !name.trim().eq_ignore_ascii_case("x-cake-stale") {
            return None;
        }
        value.trim().parse::<u64>().ok().filter(|a| *a != 0)
    });
    if let Some(at) = at {
        let _ = STALE_SINCE.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |s| {
            Some(if s == 0 { at } else { s.min(at) })
        });
    }
    at.is_some()
}

/// The `host:port` of a loopback `http://` URL, or the reason it is refused.
fn loopback_authority(base: &str) -> Result<String> {
    let Some(rest) = base.strip_prefix("http://") else {
        bail!(
            "{}: give --github gh (real GitHub through the GitHub CLI) or http:// on loopback (a fakehub)",
            cake_core::seal::redact(base)
        );
    };
    let authority = rest.split('/').next().unwrap_or("");
    let (host, port) = authority.rsplit_once(':').unwrap_or((authority, ""));
    let ok_host = matches!(host, "127.0.0.1" | "localhost" | "[::1]");
    if !ok_host || port.parse::<u16>().is_err() {
        bail!(
            "{}: only a loopback address with a port (127.0.0.1:N, localhost:N) is supported",
            cake_core::seal::redact(base)
        );
    }
    Ok(if host == "localhost" {
        format!("127.0.0.1:{port}")
    } else {
        authority.to_string()
    })
}

/// The one host a [`Token`] is ever sent to (its API is api.github.com).
pub const TOKEN_HOST: &str = "github.com";

/// A GitHub token a [`Client`] sends with. It has no `Display`, and its `Debug` shows nothing of it.
pub struct Token(String);

impl Token {
    pub fn new(s: impl Into<String>) -> Self {
        Token(s.into())
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(***)")
    }
}

/// Where requests go (`base`, as [`send`] takes it: `gh` or a loopback fakehub) and the token
/// they carry, when this client has one. Make one per repository (or per account) to act as.
#[derive(Debug)]
pub struct Client {
    base: String,
    token: Option<Token>,
    require_fresh: bool,
}

impl Client {
    /// No token of its own: gh's keyring (or the caller's `GH_TOKEN`) decides, as [`send`] does.
    pub fn ambient(base: &str) -> Self {
        Client {
            base: base.to_string(),
            token: None,
            require_fresh: false,
        }
    }

    /// Every request of this client is sent with `token`, to github.com through gh. Any other
    /// `base` (a loopback fakehub) is refused: a token is sent to [`TOKEN_HOST`] alone.
    pub fn with_token(base: &str, token: Token) -> Result<Self> {
        if base != "gh" {
            bail!(
                "{}: a token is sent to {TOKEN_HOST} only, through gh (--github gh)",
                cake_core::seal::redact(base)
            );
        }
        Ok(Client {
            base: base.to_string(),
            token: Some(token),
            require_fresh: false,
        })
    }

    /// Reject stale fallback replies while still accepting replies revalidated by the hub.
    pub fn require_fresh(mut self) -> Self {
        self.require_fresh = true;
        self
    }

    /// Send one request; returns (status, JSON body, `Null` when the body is empty or not JSON).
    pub fn send(&self, req: &Request) -> Result<(u16, Value)> {
        self.send_to(req, false)
    }

    /// [`Client::send`]; with `on_github`, gh is asked about github.com whatever the caller's
    /// `GH_HOST` says, token or not.
    pub(crate) fn send_to(&self, req: &Request, on_github: bool) -> Result<(u16, Value)> {
        self.send_with(req, on_github, self.require_fresh)
    }

    /// [`Client::send`], refusing a hub's stale answer whatever this client was made with: the
    /// read a push guard stands on.
    pub fn send_fresh(&self, req: &Request) -> Result<(u16, Value)> {
        self.send_with(req, false, true)
    }

    /// [`Client::send_to`], refusing a hub's stale answer whatever this client was made with.
    pub(crate) fn send_fresh_to(&self, req: &Request, on_github: bool) -> Result<(u16, Value)> {
        self.send_with(req, on_github, true)
    }

    fn send_with(&self, req: &Request, on_github: bool, require_fresh: bool) -> Result<(u16, Value)> {
        if self.base == "gh" {
            // `CAKE_GH` (a stand-in gh) is honoured only by a test build
            // (`cake_core::pinned_tools::STAND_INS`), and only without a token: a token goes to
            // the pinned gh, never to whatever program an environment variable names, and the
            // packaged binary reads no such variable at all. gh is never looked up by name.
            let gh = match (&self.token, std::env::var("CAKE_GH")) {
                (None, Ok(g)) if cake_core::pinned_tools::STAND_INS && !g.is_empty() => g,
                _ => cake_core::pinned_tools::gh()?.to_string_lossy().into_owned(),
            };
            return send_gh_on(&gh, req, self.token.as_ref(), on_github, require_fresh);
        }
        if self.token.is_some() {
            bail!("{}: a token is sent to {TOKEN_HOST} only", self.base);
        }
        #[cfg(unix)]
        if let Some(socket) = self.base.strip_prefix("unix:") {
            let stream = std::os::unix::net::UnixStream::connect(socket)
                .map_err(|e| anyhow::anyhow!("connecting to cake hub {socket}: {e}"))?;
            let timeout = Some(std::time::Duration::from_secs(30));
            stream.set_read_timeout(timeout)?;
            stream.set_write_timeout(timeout)?;
            return send_http_on(stream, "api.github.com", req, None, require_fresh);
        }
        send_http(&self.base, req, require_fresh)
    }

    /// [`default_branch`], asked by this client.
    pub fn default_branch(&self, repo: &str) -> Result<String> {
        Ok(repository_of(self, repo)?.default_branch)
    }

    /// [`run_plan`], sent by this client.
    pub fn run_plan(&self, reqs: &[Request]) -> Result<Vec<(String, u64)>> {
        run_plan_of(self, reqs)
    }
}

/// The GitHub base a verb talks to: its `--github` value, else `CAKE_GITHUB`, else `gh`. One
/// place picks it, so pointing every verb at a hub (or later the galaxy edge) is one setting.
/// An empty value counts as not given.
pub fn base(flag: Option<&str>) -> String {
    base_from(flag, std::env::var("CAKE_GITHUB").ok().as_deref())
}

fn base_from(flag: Option<&str>, env: Option<&str>) -> String {
    [flag, env]
        .into_iter()
        .flatten()
        .find(|v| !v.is_empty())
        .unwrap_or("gh")
        .to_string()
}

/// The GitHub base `cake land` talks to. A release build (neither a test nor feature
/// `test-tools`; [`cake_core::pinned_tools::STAND_INS`]) ignores `CAKE_GITHUB` and takes `gh`
/// alone: any `--github` other than `gh` is refused, before anything is sent. A test build
/// chooses as [`base`] does, so its tests may name a fakehub or a stand-in hub socket.
pub fn land_base(flag: Option<&str>) -> Result<String> {
    land_base_from(
        flag,
        std::env::var("CAKE_GITHUB").ok().as_deref(),
        !cake_core::pinned_tools::STAND_INS,
    )
}

/// [`land_base`] with the build mode given: `release` ignores `env` and refuses any `flag` other
/// than `gh` (an empty flag counts as not given, as in [`base`]).
pub fn land_base_from(flag: Option<&str>, env: Option<&str>, release: bool) -> Result<String> {
    if !release {
        return Ok(base_from(flag, env));
    }
    match flag.filter(|f| !f.is_empty()) {
        None | Some("gh") => Ok("gh".to_string()),
        Some(other) => bail!(
            "--github {}: cake land needs the pinned gh (--github gh); it takes no other \
             GitHub, and CAKE_GITHUB is ignored, so nothing was sent",
            cake_core::seal::redact(other)
        ),
    }
}

/// The gh configuration keys that can send a gh call somewhere else, read by asking gh itself
/// (`gh config get`), never by reading `hosts.yml` or `config.yml` (which hold tokens).
const REDIRECTING_KEYS: [&str; 2] = ["http_unix_socket", "api_host"];

/// Before the first GitHub call of `cake land`: refuses a gh whose own configuration would send
/// the call anywhere but github.com, with the pinned gh run sealed
/// ([`cake_core::pinned_tools::gh_env`]). `home` is the account's.
///
/// Refused when `gh config get <key>` is non-empty, globally or for `-h github.com`, for
/// `http_unix_socket` (every gh request goes through that Unix socket, whatever the host) or
/// `api_host` (gh's experimental alternative API hostname for a host, named in gh's
/// `config --help`, checked against gh 2.106). Also refused when gh cannot be asked.
///
/// What else under `~/.config/gh` can redirect or alter a call, and why it is not checked:
/// - `hosts.yml`: per-host `http_unix_socket` and `api_host` are what the `-h github.com` read
///   covers. A host entry for another host is never reached: every call is made with
///   `--hostname github.com` and `GH_HOST=github.com`, so only the github.com entry is read. Its
///   `oauth_token` and `user` decide who gh is, which is the account's own login, not a route.
/// - `config.yml` `aliases`: `gh api` is a built-in command, and an alias cannot shadow one.
///   Never used by cake (it passes `api`).
/// - `extensions` (`~/.local/share/gh/extensions`): run only as `gh <extension-name>`; cake runs
///   `gh api` and `gh config` alone, which an extension cannot replace. Not reached.
/// - `git_protocol`, `editor`, `prompt`, `pager`, `browser`, `clipboard`, `spinner`,
///   `telemetry`, colors: change presentation or interaction, never the destination. The pager
///   and prompts are off for a non-terminal child.
/// - `GH_*` variables (`GH_HOST`, `GH_TOKEN`, `GH_ENTERPRISE_TOKEN`, `GH_CONFIG_DIR`,
///   `GH_REPO`, `GH_PATH`, `GH_DEBUG`, `GH_BROWSER`, `GH_PAGER`), `GITHUB_TOKEN`, `HTTP_PROXY`
///   and `HTTPS_PROXY`, `XDG_CONFIG_HOME`, `XDG_*`: none reaches the child, which has
///   `env_clear` and then [`cake_core::pinned_tools::gh_env`] alone. The config directory is
///   therefore always `<account home>/.config/gh`.
/// - the proxy, TLS and DNS the machine itself provides, and any change to `~/.config/gh`
///   between this check and the call, are outside this check.
pub fn check_gh_config(home: &std::path::Path) -> Result<()> {
    let gh = cake_core::pinned_tools::gh()?;
    check_gh_config_with(&gh, home)
}

/// [`check_gh_config`] with the gh program named (a test names its stand-in).
pub fn check_gh_config_with(gh: &std::path::Path, home: &std::path::Path) -> Result<()> {
    use std::process::Stdio;
    let ask = |args: &[&str]| -> Result<String> {
        let o = cake_core::pinned_tools::sealed_gh_at(gh, home)?
            .arg("config")
            .arg("get")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| anyhow::anyhow!("run {} config get: {e}", gh.display()))?;
        if !o.status.success() {
            bail!(
                "gh config get {}: gh failed ({}): {}; its configuration could not be checked, so nothing was sent",
                cake_core::seal::redact(&args.join(" ")),
                o.status,
                cake_core::seal::redact(String::from_utf8_lossy(&o.stderr).trim())
            );
        }
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    for key in REDIRECTING_KEYS {
        for (scope, args) in [
            ("globally", vec![key]),
            ("for github.com", vec!["-h", TOKEN_HOST, key]),
        ] {
            let v = ask(&args)?;
            if !v.is_empty() {
                let v = cake_core::seal::redact(&v);
                bail!(
                    "gh config sets {key} {scope} ({v}); that would send gh's calls somewhere other than github.com. Unset it (gh config set {key} \"\"), then run cake land again; nothing was sent"
                );
            }
        }
    }
    Ok(())
}

/// Send one request; returns (status, JSON body, `Null` when the body is empty or not JSON).
/// No token of cake's: gh decides who it is ([`Client::ambient`]).
pub fn send(base: &str, req: &Request) -> Result<(u16, Value)> {
    Client::ambient(base).send(req)
}

/// The environment variable naming a cake hub's key file (`hub.key`), read for each request.
pub const HUB_KEY_FILE_ENV: &str = "CAKE_HUB_KEY_FILE";
/// The environment variable holding a cake hub's key itself; the key file wins when both are set.
pub const HUB_KEY_ENV: &str = "CAKE_HUB_KEY";

/// The hub key to send, from the key file's path and the key in the environment, as given. The
/// file is read now (the hub writes a new key at each start) and wins over the environment's
/// key. `None` when neither is set, or the one used is empty. An error when a named file cannot
/// be read, or the key could not be one header value (a control character, a space inside it).
fn hub_key_from(file: Option<&str>, env: Option<&str>) -> Result<Option<String>> {
    let raw = match (file.filter(|p| !p.is_empty()), env) {
        (Some(p), _) => std::fs::read_to_string(p)
            .map_err(|e| anyhow::anyhow!("the cake hub key file {p} ({HUB_KEY_FILE_ENV}) could not be read: {e}"))?,
        (None, Some(k)) => k.to_string(),
        (None, None) => return Ok(None),
    };
    let key = raw.trim();
    if key.is_empty() {
        return Ok(None);
    }
    if !key.bytes().all(|b| b.is_ascii_graphic()) {
        bail!("the cake hub key is not one header value (it has a space or a control character); nothing was sent");
    }
    Ok(Some(key.to_string()))
}

/// The head of one HTTP/1.1 request to the loopback `addr`; `key` adds `X-Cake-Hub-Key`.
fn http_head(addr: &str, req: &Request, len: usize, key: Option<&str>) -> String {
    let key = key.map(|k| format!("X-Cake-Hub-Key: {k}\r\n")).unwrap_or_default();
    format!(
        "{} {} HTTP/1.1\r\nHost: {addr}\r\n{key}Connection: close\r\nUser-Agent: cake-gh/{}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {len}\r\n\r\n",
        req.method, req.path, env!("CARGO_PKG_VERSION")
    )
}

/// One request to a loopback fakehub, or to a cake hub's loopback listener with its key
/// ([`HUB_KEY_FILE_ENV`], [`HUB_KEY_ENV`]). The key goes to loopback alone: `loopback_authority`
/// refuses every other address before the key is read.
fn send_http(base: &str, req: &Request, require_fresh: bool) -> Result<(u16, Value)> {
    let addr = loopback_authority(base)?;
    let key = hub_key_from(
        std::env::var(HUB_KEY_FILE_ENV).ok().as_deref(),
        std::env::var(HUB_KEY_ENV).ok().as_deref(),
    )?;
    send_http_on(
        TcpStream::connect(&addr)?,
        &addr,
        req,
        key.as_deref(),
        require_fresh,
    )
}

fn send_http_on(
    mut stream: impl Read + Write,
    host: &str,
    req: &Request,
    key: Option<&str>,
    require_fresh: bool,
) -> Result<(u16, Value)> {
    if !req.path.starts_with('/')
        || req
            .path
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        bail!("HTTP client needs a request path without whitespace or control characters");
    }
    let payload = if req.body.is_null() {
        String::new()
    } else {
        req.body.to_string()
    };
    let head = http_head(host, req, payload.len(), key);
    stream.write_all(head.as_bytes())?;
    stream.write_all(payload.as_bytes())?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let status: u16 = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow::anyhow!("no HTTP status in the reply"))?;
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    if note_stale(head) && require_fresh {
        bail!(
            "{} {}: the hub could only give a stale answer",
            req.method,
            req.path
        );
    }
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        dechunk(body)
    } else {
        body.to_string()
    };
    Ok((status, serde_json::from_str(&body).unwrap_or(Value::Null)))
}

/// The default branch of `repo` (`owner/name`) as GitHub says it now (`GET /repos/{repo}`): the
/// trunk no push may reach, whatever a plan or the clone says. An error when GitHub does not
/// answer with one, so a caller about to push stops instead of pushing unguarded. Through gh it is
/// asked of github.com (`--hostname github.com`, `GH_HOST=github.com`), whatever host the caller's
/// `GH_HOST` names: the push it guards goes to github.com.
pub fn default_branch(base: &str, repo: &str) -> Result<String> {
    Ok(repository(base, repo)?.default_branch)
}

/// What `GET /repos/{repo}` says of a repository: its default branch, and the `owner/name`
/// GitHub answers with (`full_name`), which differs from `repo` when it was renamed or
/// transferred (GitHub redirects the old name).
pub struct Repository {
    pub default_branch: String,
    /// absent when GitHub's answer has none
    pub full_name: Option<String>,
}

/// `default_branch`'s read, with the repository's `full_name` too. The same errors.
pub fn repository(base: &str, repo: &str) -> Result<Repository> {
    repository_of(&Client::ambient(base), repo)
}

/// Always asked fresh ([`Client::send_fresh_to`]), whatever `client` was made with: a signature
/// Policy check and the set of trunks no push may reach stand on this answer, so a hub's stale
/// fallback is an error here, never a default branch or a name.
fn repository_of(client: &Client, repo: &str) -> Result<Repository> {
    let path = format!("/repos/{repo}");
    let unread = |why: String| {
        anyhow::anyhow!(
            "the default branch of {repo} could not be read from GitHub ({why}), so cake cannot tell which branch is its trunk; nothing is pushed"
        )
    };
    // the gate on a push to github.com: asked of github.com, never of a caller's GH_HOST
    let (status, v) = client
        .send_fresh_to(
            &Request {
                method: "GET".into(),
                path: path.clone(),
                body: Value::Null,
                slice: None,
            },
            true,
        )
        .map_err(|e| unread(format!("{e:#}")))?;
    // exactly a 200: no other status is this repository's answer
    if status != 200 {
        return Err(unread(format!("GET {path} -> {status}")));
    }
    match v["default_branch"].as_str() {
        // a default that is no branch name would leave the real trunk out of the set no push
        // may reach
        Some(b) if crate::git_data::is_branch_name(b) => Ok(Repository {
            default_branch: b.to_string(),
            full_name: v["full_name"]
                .as_str()
                .filter(|n| !n.is_empty())
                .map(String::from),
        }),
        Some(b) if !b.is_empty() => Err(unread(format!(
            "GET {path} named {b:?} as its default branch, which is not a branch name"
        ))),
        _ => Err(unread(format!("GET {path} named no default_branch"))),
    }
}

/// [`repository`] for a caller about to push or open a pull request on the answer: asked fresh
/// (a hub's stale fallback is an error, [`Client::require_fresh`]) and answered for exactly
/// `repo` (`full_name`, letter case aside: a renamed or transferred repository answers with
/// another name). The same errors, and one more for another name or none.
pub fn repository_exact(base: &str, repo: &str) -> Result<Repository> {
    let r = repository_of(&Client::ambient(base).require_fresh(), repo)?;
    let same = r
        .full_name
        .as_deref()
        .is_some_and(|n| n.eq_ignore_ascii_case(repo));
    if !same {
        bail!(
            "GitHub answers {repo} with {:?}: renamed, transferred or unread, so a push would go somewhere {repo} does not name; nothing is pushed",
            r.full_name
        );
    }
    Ok(r)
}

fn dechunk(mut s: &str) -> String {
    let mut out = String::new();
    while let Some((size, rest)) = s.split_once("\r\n") {
        let Ok(n) = usize::from_str_radix(size.trim(), 16) else {
            break;
        };
        if n == 0 || rest.len() < n {
            break;
        }
        out.push_str(&rest[..n]);
        s = rest[n..].trim_start_matches("\r\n");
    }
    out
}

/// Run a plan against `base`: PRs first, then stacks with the real numbers. Stops at the first
/// non-2xx. Returns (slice id, PR number) in creation order.
pub fn run_plan(base: &str, reqs: &[Request]) -> Result<Vec<(String, u64)>> {
    run_plan_of(&Client::ambient(base), reqs)
}

fn run_plan_of(client: &Client, reqs: &[Request]) -> Result<Vec<(String, u64)>> {
    let mut made: Vec<(String, u64)> = Vec::new();
    for r in reqs {
        let mut sent = r.clone();
        substitute(&mut sent.body, &made)?;
        sent.path = substitute_path(&sent.path, &made)?;
        let (status, reply) = client.send(&sent)?;
        // GraphQL reports a failure as a 200 with `errors`
        if status >= 300 || reply.get("errors").is_some_and(|e| !e.is_null()) {
            bail!("{} {} -> {status}: {reply}", r.method, r.path);
        }
        if let (Some(id), Some(n)) = (&r.slice, reply.get("number").and_then(Value::as_u64)) {
            made.push((id.clone(), n));
        }
    }
    Ok(made)
}

/// One request through `gh api` (`gh` is the GitHub CLI binary to run). REST: `gh api -X METHOD
/// PATH -i [--input -]`; `/graphql`: `gh api graphql -i --input -`. The status comes from the `-i`
/// status line, so a 4xx is an answer, not an error.
pub fn send_gh(gh: &str, req: &Request) -> Result<(u16, Value)> {
    send_gh_as(gh, req, None)
}

/// [`send_gh`], with `token` (when given) as gh's `GH_TOKEN`, for github.com alone: gh is run
/// with `--hostname github.com` and `GH_HOST=github.com`, without the caller's `GITHUB_TOKEN`,
/// `GH_ENTERPRISE_TOKEN` or `GITHUB_ENTERPRISE_TOKEN`, and a path that is not a plain API path
/// (a URL, `//host/…`) is refused before gh is started. With `None` it is [`send_gh`] unchanged.
pub fn send_gh_as(gh: &str, req: &Request, token: Option<&Token>) -> Result<(u16, Value)> {
    send_gh_on(gh, req, token, false, false)
}

/// [`send_gh_as`]; with `on_github` gh is pointed at github.com (`--hostname github.com` and
/// `GH_HOST=github.com`) even without a token, for a read about a repository on github.com that a
/// caller's `GH_HOST` must not send to another host. A token always points it there.
fn send_gh_on(
    gh: &str,
    req: &Request,
    token: Option<&Token>,
    on_github: bool,
    require_fresh: bool,
) -> Result<(u16, Value)> {
    use std::process::Stdio;
    let on_github = on_github || token.is_some();
    if token.is_some()
        && (!req.path.starts_with('/') || req.path.starts_with("//") || req.path.contains("://"))
    {
        bail!(
            "{}: not an API path on {TOKEN_HOST}; a token is sent to {TOKEN_HOST} only, so nothing was sent",
            req.path
        );
    }
    // sealed: none of the caller's environment (`GH_*`, `GITHUB_*`, `HTTPS_PROXY`, `XDG_*`, its
    // `PATH` or `HOME`) reaches gh; `gh_env` pins `GH_HOST` to github.com
    let home = cake_core::pinned_tools::account_home()?;
    let mut c = cake_core::pinned_tools::sealed_gh_at(std::path::Path::new(gh), &home)?;
    if let Some(t) = token {
        c.env("GH_TOKEN", &t.0);
    }
    c.arg("api");
    if on_github {
        c.args(["--hostname", TOKEN_HOST]);
    }
    if req.path == "/graphql" {
        c.arg("graphql");
    } else {
        c.args(["-X", &req.method, req.path.trim_start_matches('/')]);
    }
    c.arg("-i");
    let body = (!req.body.is_null()).then(|| req.body.to_string());
    if body.is_some() {
        c.args(["--input", "-"]);
    }
    c.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // ETXTBSY ("Text file busy", os error 26): a program just written is still open for writing in a
    // child that another thread forked before closing it, until that child execs. It clears in
    // moments, so spawn again a few times (as Go's os/exec does). Seen on CI: run 46813029079.
    let mut tries = 0;
    let mut child = loop {
        match c.spawn() {
            Err(e) if e.raw_os_error() == Some(26) && tries < 20 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(10 * tries));
            }
            r => break r.map_err(|e| anyhow::anyhow!("run {gh}: {e}"))?,
        }
    };
    {
        let mut i = child.stdin.take().expect("piped");
        if let Some(b) = &body {
            i.write_all(b.as_bytes())?;
        }
    }
    let o = child.wait_with_output()?;
    let failed = !o.status.success();
    let text = String::from_utf8_lossy(&o.stdout).replace("\r\n", "\n");
    let Some(status) = text
        .lines()
        .next()
        .filter(|l| l.starts_with("HTTP/"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
    else {
        bail!(
            "{gh} api {}: no HTTP status: {}",
            req.path,
            cake_core::seal::redact(String::from_utf8_lossy(&o.stderr).trim())
        );
    };
    // gh exits non-zero for a 4xx or 5xx answer (that is an answer here) but also when it failed
    // otherwise; a failed gh whose output looks like a 2xx (or 3xx) head is not an answer
    if failed && !(400..600).contains(&status) {
        bail!(
            "{gh} api {}: gh failed ({}) though its output began HTTP {status}: {}",
            req.path,
            o.status,
            cake_core::seal::redact(String::from_utf8_lossy(&o.stderr).trim())
        );
    }
    // `-i` prints the answer's head first: a stale answer from the hub says so there
    let header = text.split_once("\n\n").map_or(text.as_str(), |(h, _)| h);
    if note_stale(header) && require_fresh {
        bail!(
            "{} {}: the hub could only give a stale answer",
            req.method,
            req.path
        );
    }
    let body = text.split_once("\n\n").map(|(_, b)| b).unwrap_or("");
    Ok((status, serde_json::from_str(body).unwrap_or(Value::Null)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_github_or_gh_value_is_printed_without_userinfo() {
        let e = format!("{:#}", land_base_from(Some("https://user:secret@h.invalid/x"), None, true).unwrap_err());
        assert!(!e.contains("user:secret") && e.contains("h.invalid/x"), "{e}");
        let e = format!("{:#}", loopback_authority("http://user:secret@h.invalid:1/x").unwrap_err());
        assert!(!e.contains("user:secret") && e.contains("h.invalid"), "{e}");
    }

    #[test]
    fn a_release_land_ignores_the_environment_and_takes_gh_alone() {
        assert_eq!(land_base_from(None, Some("unix:/x.sock"), true).unwrap(), "gh");
        assert_eq!(land_base_from(Some(""), Some("http://127.0.0.1:1"), true).unwrap(), "gh");
        assert_eq!(land_base_from(Some("gh"), Some("unix:/x.sock"), true).unwrap(), "gh");
    }

    #[test]
    fn a_release_land_refuses_any_other_github_and_says_it_needs_the_pinned_gh() {
        for flag in ["unix:/x.sock", "http://127.0.0.1:1", "gh2", "/usr/bin/gh"] {
            let e = land_base_from(Some(flag), None, true).unwrap_err().to_string();
            assert!(e.contains("needs the pinned gh") && e.contains(flag), "{e}");
        }
    }

    #[test]
    fn a_test_land_chooses_as_the_other_verbs_do() {
        assert_eq!(land_base_from(None, Some("unix:/x.sock"), false).unwrap(), "unix:/x.sock");
        assert_eq!(
            land_base_from(Some("http://127.0.0.1:1"), Some("unix:/x"), false).unwrap(),
            "http://127.0.0.1:1"
        );
        assert_eq!(land_base_from(None, None, false).unwrap(), "gh");
    }

    fn get() -> Request {
        Request {
            method: "GET".into(),
            path: "/user".into(),
            body: Value::Null,
            slice: None,
        }
    }

    #[test]
    fn fresh_client_refuses_a_stale_hub_reply() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let respond = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nX-Cake-Stale: 1\r\nContent-Length: 2\r\n\r\n{}")
                .unwrap();
        });
        let result = Client::ambient(&base).require_fresh().send(&get());
        assert!(result.unwrap_err().to_string().contains("stale answer"));
        respond.join().unwrap();
    }

    /// `repository`, `default_branch` and a client's own `default_branch` refuse a hub's stale
    /// answer though the client was not made fresh: `cake pr open` and `cake stand --push` put
    /// their signature Policy check and their trunk set on this read.
    #[test]
    fn the_repository_read_refuses_a_stale_hub_reply_from_any_client() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;

        let stale = || {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let respond = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let body = r#"{"full_name":"o/r","default_branch":"main"}"#;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nX-Cake-Stale: 1\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
            });
            (base, respond)
        };
        let (base, respond) = stale();
        let e = repository(&base, "o/r").err().unwrap().to_string();
        assert!(e.contains("stale answer") && e.contains("nothing is pushed"), "{e}");
        respond.join().unwrap();
        let (base, respond) = stale();
        let e = default_branch(&base, "o/r").unwrap_err().to_string();
        assert!(e.contains("stale answer"), "{e}");
        respond.join().unwrap();
        let (base, respond) = stale();
        let e = Client::ambient(&base).default_branch("o/r").unwrap_err().to_string();
        assert!(e.contains("stale answer"), "{e}");
        respond.join().unwrap();
    }

    #[test]
    fn the_base_is_the_flag_then_cake_github_then_gh() {
        let hub = "http://127.0.0.1:8443";
        assert_eq!(base_from(Some("gh"), Some(hub)), "gh");
        assert_eq!(base_from(Some(hub), None), hub);
        assert_eq!(base_from(None, Some(hub)), hub);
        assert_eq!(base_from(None, None), "gh");
        // an empty value is not given: `--github ""` or `CAKE_GITHUB=` falls through
        assert_eq!(base_from(Some(""), Some(hub)), hub);
        assert_eq!(base_from(None, Some("")), "gh");
    }

    #[test]
    fn the_hub_key_is_one_header_sent_only_when_a_key_is_set() {
        let with = http_head("127.0.0.1:8443", &get(), 0, Some("k3y"));
        assert!(with.starts_with("GET /user HTTP/1.1\r\nHost: 127.0.0.1:8443\r\nX-Cake-Hub-Key: k3y\r\n"), "{with}");
        assert!(with.ends_with("Content-Length: 0\r\n\r\n"), "{with}");
        let without = http_head("127.0.0.1:8443", &get(), 0, None);
        assert!(!without.to_ascii_lowercase().contains("x-cake-hub-key"), "{without}");
    }

    #[test]
    fn the_key_file_is_read_each_time_and_wins_over_the_environments_key() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("hub.key");
        let path = p.to_str().unwrap();
        std::fs::write(&p, "first\n").unwrap();
        assert_eq!(hub_key_from(Some(path), Some("env")).unwrap().as_deref(), Some("first"));
        // the hub started again and wrote a new key: the next request sends the new one
        std::fs::write(&p, "second\n").unwrap();
        assert_eq!(hub_key_from(Some(path), None).unwrap().as_deref(), Some("second"));
        assert_eq!(hub_key_from(None, Some(" env ")).unwrap().as_deref(), Some("env"));
        // no key set, or an empty one: no header
        assert_eq!(hub_key_from(None, None).unwrap(), None);
        assert_eq!(hub_key_from(Some(""), Some("")).unwrap(), None);
        // a named file that is not there is an error, not a keyless request
        let gone = dir.path().join("gone");
        assert!(hub_key_from(Some(gone.to_str().unwrap()), Some("env")).is_err());
        // a key that could add a header of its own is refused
        assert!(hub_key_from(None, Some("a\r\nX-Other: b")).is_err());
        assert!(hub_key_from(None, Some("a b")).is_err());
    }

    #[test]
    fn the_key_is_never_read_for_an_address_that_is_not_loopback() {
        assert!(loopback_authority("http://example.com:80").is_err());
        assert!(loopback_authority("https://127.0.0.1:8443").is_err());
        assert_eq!(loopback_authority("http://localhost:8443").unwrap(), "127.0.0.1:8443");
    }
}
