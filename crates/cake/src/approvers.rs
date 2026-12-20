//! Who may approve a `cake land`, by what the landing touches (bdelanghe/home; Bobby's risk review
//! 2026-11-10, ~/.lobby/ops/decisions/RISK-2026-11-10-what-needs-bobby.md).
//!
//! Each changed file of the run being landed (trunk merge base to the top PR's head) is put in
//! zero or more classes. A landing that touches any class needs `--approval <chitin msg id>`
//! naming its plan sha256, from a signer every touched class allows. Unclassified files land on
//! green, as before. The delegable classes and their approvers are `policy/approvers.toml`
//! (compiled in); `bobby` may approve anything; `bobby-only` is never delegable:
//! - `own-pin`: pins of our own repos (pins/*.json, flake.lock nodes, flake.nix input urls whose
//!   owner is ours), same repo and ref as before;
//! - `upstream-pin`: a third-party flake.lock node that only moves its rev (same owner, repo and
//!   ref; never backwards), and only once the head's `eval` has been green for the soak;
//! - `authority-narrowing`: an authority list (grants, keys, signers, reviewed revs) that only
//!   loses lines, none of them Bobby's own;
//! - `secret-ref`: added `op://` references;
//! - `bobby-only`: everything else in those files, every rule file, credential and pin code,
//!   literal secret material, and anything that cannot be read (fail closed).

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const POLICY: &str = include_str!("../policy/approvers.toml");
pub const BOBBY: &str = "bobby";

/// Bobby's git signing key (gpg.format=ssh, user.signingkey), compiled in: the one key whose
/// signature `cake land --queue / --prs` and `cake verify-signed` count as his. Taken once, when
/// this was written, from the public line in his git allowed-signers file and checked to hash to
/// [`BOBBY_GIT_FINGERPRINT`]; no file is read for it at run time. A second key in that file is
/// not his signing key and is not trusted here.
pub const BOBBY_GIT_PRINCIPAL: &str = "1240090+bdelanghe@users.noreply.github.com";
pub const BOBBY_GIT_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPTkNpBbmLH/sBG4oNFWP0VTCLxtLaPRxh+OrXTIQVbk";
pub const BOBBY_GIT_FINGERPRINT: &str = "SHA256:UjassJ0X7kOsmZ5KH0+0GjjbSmJ4iB5Alv+NvimyxPU";

/// The pinned git signing key: always Bobby's in a packaged build. A build with the
/// `test-signers` feature (tests only) takes `CAKE_TEST_GIT_SIGNER` instead when it is set:
/// `<principal> <key type> <base64> <SHA256 fingerprint>`, a throwaway key's.
pub fn git_signer() -> Result<cake_core::signed_by::Key> {
    #[cfg(feature = "test-signers")]
    if let Ok(line) = std::env::var("CAKE_TEST_GIT_SIGNER") {
        let w: Vec<&str> = line.split_whitespace().collect();
        if w.len() != 4 {
            bail!("CAKE_TEST_GIT_SIGNER is not `<principal> <type> <base64> <fingerprint>`");
        }
        return Ok(cake_core::signed_by::Key {
            principal: w[0].to_string(),
            public: format!("{} {}", w[1], w[2]),
            fingerprint: w[3].to_string(),
        });
    }
    Ok(cake_core::signed_by::Key {
        principal: BOBBY_GIT_PRINCIPAL.to_string(),
        public: BOBBY_GIT_KEY.to_string(),
        fingerprint: BOBBY_GIT_FINGERPRINT.to_string(),
    })
}

/// The options every signing git call carries (`git <these> commit-tree -S …`): SSH signing by
/// [`cake_core::signed_by::ssh_keygen`], so the program that signs is never the ambient
/// `gpg.ssh.program` or one found on `PATH`. The key is still the user's own (`user.signingkey`),
/// and what was signed is held to cake's own check afterwards ([`git_signer`]), which has the
/// final word. A `test-signers` build alone may name another program through
/// `CAKE_TEST_GIT_SIGNING_PROGRAM` (the tests' wrapper of the same ssh-keygen, which logs each
/// signature).
pub fn git_signing_args() -> Vec<String> {
    let args = |program: &str| {
        vec![
            "-c".to_string(),
            "gpg.format=ssh".to_string(),
            "-c".to_string(),
            format!("gpg.ssh.program={program}"),
        ]
    };
    #[cfg(feature = "test-signers")]
    if let Ok(program) = std::env::var("CAKE_TEST_GIT_SIGNING_PROGRAM") {
        return args(&program);
    }
    args(cake_core::signed_by::ssh_keygen())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Class {
    OwnPin,
    UpstreamPin,
    AuthorityNarrowing,
    SecretRef,
    BobbyOnly,
}

impl Class {
    pub fn name(self) -> &'static str {
        match self {
            Class::OwnPin => "own-pin",
            Class::UpstreamPin => "upstream-pin",
            Class::AuthorityNarrowing => "authority-narrowing",
            Class::SecretRef => "secret-ref",
            Class::BobbyOnly => "bobby-only",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Hit {
    pub class: Class,
    pub path: String,
    pub why: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Policy {
    pub repos: Vec<String>,
    pub own_owners: Vec<String>,
    pub soak_hours: u64,
    pub approvers: BTreeMap<String, Vec<String>>,
}

impl Policy {
    pub fn compiled() -> Result<Policy> {
        Policy::parse(POLICY)
    }

    /// Fails closed: an unknown class name (a typo, or an attempt to name `bobby-only`) is an error.
    pub fn parse(text: &str) -> Result<Policy> {
        let p: Policy = toml::from_str(text).context("policy/approvers.toml")?;
        for k in p.approvers.keys() {
            if ![
                Class::OwnPin,
                Class::UpstreamPin,
                Class::AuthorityNarrowing,
                Class::SecretRef,
            ]
            .iter()
            .any(|c| c.name() == k)
            {
                bail!("policy/approvers.toml: {k:?} is not a delegable class");
            }
        }
        Ok(p)
    }

    /// GitHub matches an owner and a repository name without regard to case, so `BDelanghe/Home`
    /// is the same repository as `bdelanghe/home` and is covered like it.
    pub fn covers(&self, repo: &str) -> bool {
        self.repos.iter().any(|r| r.eq_ignore_ascii_case(repo))
    }

    /// Who may approve one class: bobby always, plus the policy's list for a delegable class.
    pub fn allowed(&self, c: Class) -> BTreeSet<String> {
        let mut s = BTreeSet::from([BOBBY.to_string()]);
        if c != Class::BobbyOnly {
            s.extend(self.approvers.get(c.name()).cloned().unwrap_or_default());
        }
        s
    }

    /// Every signer the policy names anywhere (the approval is resolved against these first).
    pub fn signers(&self) -> Vec<String> {
        let mut s = BTreeSet::from([BOBBY.to_string()]);
        for v in self.approvers.values() {
            s.extend(v.iter().cloned());
        }
        s.into_iter().collect()
    }

    /// Who may approve a landing with these hits: everyone every touched class allows.
    pub fn required(&self, hits: &[Hit]) -> BTreeSet<String> {
        let mut s: Option<BTreeSet<String>> = None;
        for h in hits {
            let a = self.allowed(h.class);
            s = Some(match s {
                None => a,
                Some(p) => p.intersection(&a).cloned().collect(),
            });
        }
        s.unwrap_or_default()
    }

    fn own(&self, owner: &str) -> bool {
        self.own_owners.iter().any(|o| o.eq_ignore_ascii_case(owner))
    }
}

/// One changed file of the run: git's status letter (A, M, D, R…), its path, a rename's source,
/// and its text at the merge base and at the head (None: absent there, or unreadable).
#[derive(Debug, Clone)]
pub struct Change {
    pub status: char,
    pub path: String,
    pub old_path: Option<String>,
    pub base: Option<String>,
    pub head: Option<String>,
}

/// What the soak is measured from: the head's `eval` green time and now, unix seconds.
#[derive(Debug, Clone, Copy)]
pub struct Clock {
    pub eval_green_at: Option<u64>,
    pub now: u64,
}

/// Authority lists: only-removing lines narrows them.
fn authority_list(p: &str) -> bool {
    matches!(
        p,
        "programs/perm-brokers/declared-grants.json"
            | "hosts/chitin-pubkeys.nix"
            | "lobby-seats/chitin-keys.json"
            | "seat-contracts/chitin-keys.json"
            | ".github/allowed_signers"
            | ".github/reviewed-lobby-revs"
    ) || (p.starts_with("tests/tier0-") && p.ends_with(".txt"))
}

/// Rule files: no direction can be read off a diff, so any change is Bobby's.
fn rule_file(p: &str) -> Option<&'static str> {
    if p.starts_with(".github/") {
        return Some("CI, rulesets and the auto-merge judge (.github)");
    }
    // home renames lobby-seats/ to seat-contracts/; both names stay rule files.
    if p.starts_with("lobby-seats/") || p.starts_with("seat-contracts/") {
        return Some("seat contracts: grants, instructedBy, charters, deny lists");
    }
    if p.starts_with("programs/perm-brokers/") {
        return Some("permission brokers");
    }
    if matches!(
        p,
        "programs/chitin-inbox.nix"
            | "programs/chitin-approve.nix"
            | "programs/chitin-seat-keys.nix"
            | "programs/approvals.nix"
            | "programs/fleet-map/keeper.ts"
    ) || p.starts_with("programs/approvals/")
        || p.starts_with("programs/chitin-seat-keys/")
    {
        return Some("approval, keeper and chitin trust code");
    }
    if p == "bin/credential"
        || p.starts_with("programs/credential")
        || p == "programs/claude-gateway-token.nix"
        || p == "bin/claude-gateway-token"
    {
        return Some("credential code");
    }
    if p.starts_with("pins/") && !p.ends_with(".json") {
        return Some("pin code (how a pin is fetched, built and installed)");
    }
    None
}

/// Lines Bobby's own trust hangs on: a narrowing never removes them (that would lock him out).
fn bobbys(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    l.contains("bobby") || l.contains("bdelanghe")
}

/// Literal secret material on an added line.
fn secret_material(line: &str) -> bool {
    let tok = [
        "PRIVATE KEY-----",
        "AGE-SECRET-KEY-",
        "ghp_",
        "gho_",
        "ghs_",
        "github_pat_",
        "sk-ant-",
        "xoxb-",
        "xoxp-",
    ];
    if tok.iter().any(|t| line.contains(t)) {
        return true;
    }
    // an AWS access key id: AKIA + 16 upper-case letters or digits
    line.match_indices("AKIA").any(|(i, _)| {
        let r = &line[i + 4..];
        r.len() >= 16
            && r[..16]
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    })
}

fn norm(l: &str) -> &str {
    l.trim().trim_end_matches(',').trim_end()
}

/// Lines of `b` not matched in `a` (a multiset difference, normalized).
fn added<'x>(a: &str, b: &'x str) -> Vec<&'x str> {
    let mut have: BTreeMap<&str, usize> = BTreeMap::new();
    for l in a.lines() {
        *have.entry(norm(l)).or_default() += 1;
    }
    b.lines()
        .filter(|l| match have.get_mut(norm(l)) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .collect()
}

/// `head` is `base` with some lines taken out, nothing added or reordered (normalized lines).
fn only_removes(base: &str, head: &str) -> bool {
    let mut b = base.lines().map(norm);
    head.lines().map(norm).all(|h| b.any(|x| x == h))
}

/// The owner of a github repo named by a flake url or a pin's `repo` url: `github:o/r`,
/// `scheme://[user@]github.com/o/r` or scp-like `[user@]github.com:o/r`. The host must be
/// github.com; "github.com/" elsewhere in a url (a path, a query, another host's name) is not.
fn url_owner(u: &str) -> Option<String> {
    let rest = match u.strip_prefix("github:") {
        Some(r) => r,
        None => {
            let (host, path) = match u.split_once("://") {
                Some((_, r)) => r.split_once('/')?,
                None => u.split_once(':')?,
            };
            // `?`, `#` or `\` before the first `/` ends the authority for a real URL parser
            // (`https://evil.example?@github.com/...` is host evil.example), so refuse it
            if host.contains(['?', '#', '\\']) {
                return None;
            }
            let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
            if host != "github.com" {
                return None;
            }
            path
        }
    };
    let o = rest.split('/').next()?;
    (!o.is_empty() && rest.contains('/')).then(|| o.to_string())
}

/// A flake.lock node's owner: github owner, or the owner in a git/tarball url.
fn node_owner(n: &Value) -> Option<String> {
    let l = &n["locked"];
    match l["type"].as_str()? {
        "github" => l["owner"].as_str().map(String::from),
        _ => l["url"].as_str().and_then(url_owner),
    }
}

fn strip_moving(n: &Value) -> Value {
    let mut n = n.clone();
    if let Some(l) = n["locked"].as_object_mut() {
        for k in ["rev", "narHash", "lastModified", "revCount"] {
            l.remove(k);
        }
    }
    n
}

fn flake_lock(p: &Policy, path: &str, base: &str, head: &str, clk: Clock, out: &mut Vec<Hit>) {
    let hit = |out: &mut Vec<Hit>, class, why: String| {
        out.push(Hit {
            class,
            path: path.into(),
            why,
        })
    };
    let (Ok(b), Ok(h)) = (
        serde_json::from_str::<Value>(base),
        serde_json::from_str::<Value>(head),
    ) else {
        return hit(out, Class::BobbyOnly, "flake.lock does not parse".into());
    };
    let (Some(bn), Some(hn)) = (b["nodes"].as_object(), h["nodes"].as_object()) else {
        return hit(out, Class::BobbyOnly, "flake.lock has no nodes".into());
    };
    if b["version"] != h["version"] || b["root"] != h["root"] {
        return hit(out, Class::BobbyOnly, "flake.lock version or root moved".into());
    }
    let root = b["root"].as_str().unwrap_or("root");
    let names: BTreeSet<&String> = bn.keys().chain(hn.keys()).collect();
    let soaked = clk
        .eval_green_at
        .is_some_and(|g| clk.now >= g + p.soak_hours * 3600);
    for k in names {
        let (bv, hv) = (bn.get(k.as_str()), hn.get(k.as_str()));
        if bv == hv {
            continue;
        }
        if k == root {
            // the root's input map: every input it adds, drops or re-targets must be a node of ours
            let (bi, hi) = (
                bv.map(|v| v["inputs"].clone()).unwrap_or(Value::Null),
                hv.map(|v| v["inputs"].clone()).unwrap_or(Value::Null),
            );
            let (bi, hi) = (
                bi.as_object().cloned().unwrap_or_default(),
                hi.as_object().cloned().unwrap_or_default(),
            );
            let keys: BTreeSet<&String> = bi.keys().chain(hi.keys()).collect();
            for i in keys {
                if bi.get(i) == hi.get(i) {
                    continue;
                }
                let ours = [bi.get(i), hi.get(i)].into_iter().flatten().all(|t| {
                    t.as_str()
                        .and_then(|n| hn.get(n).or_else(|| bn.get(n)))
                        .and_then(node_owner)
                        .is_some_and(|o| p.own(&o))
                });
                if ours {
                    hit(out, Class::OwnPin, format!("root input {i} (ours)"));
                } else {
                    hit(
                        out,
                        Class::BobbyOnly,
                        format!("root input {i} added, dropped or re-targeted to a node not ours"),
                    );
                }
            }
            continue;
        }
        let owner = hv.or(bv).and_then(node_owner);
        let ours = owner.as_deref().is_some_and(|o| p.own(o));
        match (bv, hv) {
            (Some(bv), Some(hv)) => {
                if strip_moving(bv) != strip_moving(hv) {
                    hit(
                        out,
                        Class::BobbyOnly,
                        format!("node {k} changes more than its rev (owner, repo, ref, inputs or type)"),
                    );
                    continue;
                }
                let (bl, hl) = (
                    bv["locked"]["lastModified"].as_u64(),
                    hv["locked"]["lastModified"].as_u64(),
                );
                if let (Some(bl), Some(hl)) = (bl, hl)
                    && hl < bl
                {
                    hit(out, Class::BobbyOnly, format!("node {k} goes backwards"));
                    continue;
                }
                if ours {
                    hit(out, Class::OwnPin, format!("node {k} ({})", owner.unwrap_or_default()));
                } else if soaked {
                    hit(
                        out,
                        Class::UpstreamPin,
                        format!("node {k} ({}), soaked", owner.unwrap_or_default()),
                    );
                } else {
                    hit(
                        out,
                        Class::BobbyOnly,
                        format!(
                            "node {k} ({}) is third-party and has not soaked {}h since eval went green",
                            owner.unwrap_or_default(),
                            p.soak_hours
                        ),
                    );
                }
            }
            (None, Some(_)) if ours => hit(out, Class::OwnPin, format!("new node {k} (ours)")),
            (None, Some(_)) => hit(
                out,
                Class::BobbyOnly,
                format!("new node {k}, owner {:?} is not ours", owner),
            ),
            (Some(_), None) if ours => hit(out, Class::OwnPin, format!("node {k} dropped (ours)")),
            (Some(_), None) => hit(out, Class::UpstreamPin, format!("node {k} dropped")),
            (None, None) => {}
        }
    }
}

/// An own artifact's hash line, `NAME_SHA256 = "<hash>";` (or `_HASH`), whose NAME starts with
/// an own flake.lock node this run moves (fold-core → FOLD_CORE_…): (name, hash).
fn pin_hash_line(l: &str, moved_own: &BTreeSet<String>) -> Option<(String, String)> {
    let (lhs, rhs) = l.trim().split_once('=')?;
    let name = lhs.trim();
    if !(name.ends_with("_SHA256") || name.ends_with("_HASH"))
        || !name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        return None;
    }
    let v = rhs.trim().strip_suffix(';')?.trim();
    let v = v.strip_prefix('"')?.strip_suffix('"')?;
    let hex = v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit());
    let sri = v.strip_prefix("sha256-").is_some_and(|b| {
        b.len() == 44
            && b
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'='))
    });
    if !(hex || sri) {
        return None;
    }
    let ours = moved_own.iter().any(|n| {
        let p = format!("{}_", n.to_ascii_uppercase().replace('-', "_"));
        name.starts_with(&p)
    });
    ours.then(|| (name.to_string(), v.to_string()))
}

/// flake.nix: every line that changes is an input `url = "...";` (every added url ours), or the
/// hash line of an own artifact whose flake.lock node this run moves, replacing that same line.
fn flake_nix(
    p: &Policy,
    path: &str,
    base: &str,
    head: &str,
    moved_own: &BTreeSet<String>,
    out: &mut Vec<Hit>,
) {
    let url_of = |l: &str| -> Option<String> {
        let (lhs, rhs) = l.trim().split_once('=')?;
        let lhs = lhs.trim();
        if !(lhs == "url" || lhs.ends_with(".url")) {
            return None;
        }
        let rhs = rhs.trim().strip_suffix(';')?.trim();
        Some(rhs.strip_prefix('"')?.strip_suffix('"')?.to_string())
    };
    let removed = added(head, base);
    let new = added(base, head);
    // hash lines: only a replacement (the same name once on each side) counts
    let names = |ls: &[&str]| -> Vec<String> {
        ls.iter()
            .filter_map(|l| pin_hash_line(l, moved_own).map(|(n, _)| n))
            .collect()
    };
    let (mut rn, mut nn) = (names(&removed), names(&new));
    rn.sort();
    nn.sort();
    let replaced: BTreeSet<String> = if rn == nn && rn.windows(2).all(|w| w[0] != w[1]) {
        nn.into_iter().collect()
    } else {
        BTreeSet::new()
    };
    let is_hash = |l: &str| pin_hash_line(l, moved_own).is_some_and(|(n, _)| replaced.contains(&n));
    for l in &new {
        if is_hash(l) {
            let (n, _) = pin_hash_line(l, moved_own).unwrap_or_default();
            out.push(Hit {
                class: Class::OwnPin,
                path: path.into(),
                why: format!("{n} moves with its own flake.lock node"),
            });
        }
    }
    // the incoming line first, so a refusal names what the head brings in
    for l in new.iter().chain(removed.iter()) {
        if is_hash(l) {
            continue;
        }
        if url_of(l).is_none() {
            out.push(Hit {
                class: Class::BobbyOnly,
                path: path.into(),
                why: format!("flake.nix changes more than input urls: {:?}", l.trim()),
            });
            return;
        }
    }
    for l in new.iter().filter(|l| !is_hash(l)) {
        let u = url_of(l).unwrap_or_default();
        let ours = url_owner(&u).is_some_and(|o| p.own(&o));
        out.push(Hit {
            class: if ours { Class::OwnPin } else { Class::BobbyOnly },
            path: path.into(),
            why: if ours {
                format!("input url {u} (ours)")
            } else {
                format!("input url {u} is not one of our owners")
            },
        });
    }
}

/// pins/<owner>/<name>.json: the same repo and ref as before, a repo of ours.
fn pin_json(p: &Policy, path: &str, base: Option<&str>, head: &str, out: &mut Vec<Hit>) {
    let h: Option<Value> = serde_json::from_str(head).ok();
    let b: Option<Value> = base.and_then(|t| serde_json::from_str(t).ok());
    let Some(h) = h else {
        return out.push(Hit {
            class: Class::BobbyOnly,
            path: path.into(),
            why: "pin does not parse".into(),
        });
    };
    let repo = h["repo"].as_str().unwrap_or("");
    let ours = url_owner(repo).is_some_and(|o| p.own(&o));
    let same = match (&b, base) {
        (Some(b), _) => b["repo"] == h["repo"] && b["ref"] == h["ref"],
        (None, None) => true, // a new pin
        (None, Some(_)) => false,
    };
    let (class, why) = match (ours, same) {
        (true, true) => (Class::OwnPin, format!("pin of {repo} (ours)")),
        (false, _) => (Class::BobbyOnly, format!("pin of {repo:?}: not one of our owners")),
        (true, false) => (Class::BobbyOnly, "pin changes its repo or ref".into()),
    };
    out.push(Hit {
        class,
        path: path.into(),
        why,
    });
}

/// The own flake.lock nodes a run moves by rev alone (what an own artifact hash line may follow).
fn moved_own_nodes(p: &Policy, changes: &[Change]) -> BTreeSet<String> {
    let mut s = BTreeSet::new();
    for c in changes.iter().filter(|c| c.path == "flake.lock") {
        let (Some(b), Some(h)) = (&c.base, &c.head) else {
            continue;
        };
        let (Ok(b), Ok(h)) = (
            serde_json::from_str::<Value>(b),
            serde_json::from_str::<Value>(h),
        ) else {
            continue;
        };
        let (Some(bn), Some(hn)) = (b["nodes"].as_object(), h["nodes"].as_object()) else {
            continue;
        };
        for (k, hv) in hn {
            if let Some(bv) = bn.get(k)
                && bv != hv
                && strip_moving(bv) == strip_moving(hv)
                && node_owner(hv).is_some_and(|o| p.own(&o))
            {
                s.insert(k.clone());
            }
        }
    }
    s
}

/// The classes of one changed file; `moved_own`: the own lock nodes the whole run moves.
fn classify_in(p: &Policy, c: &Change, clk: Clock, moved_own: &BTreeSet<String>) -> Vec<Hit> {
    let mut out = vec![];
    let bobby = |out: &mut Vec<Hit>, path: &str, why: String| {
        out.push(Hit {
            class: Class::BobbyOnly,
            path: path.into(),
            why,
        })
    };
    // a rename's source counts as a removal of that path
    if let Some(o) = &c.old_path
        && o != &c.path
        && (authority_list(o) || rule_file(o).is_some() || o == "flake.lock" || o == "flake.nix" || o.starts_with("pins/"))
    {
        bobby(&mut out, o, "an authority, rule or pin file is renamed away".into());
    }
    let path = c.path.as_str();
    let deleted = c.status == 'D';
    // what is added anywhere: secret material is Bobby's, an op:// reference is wiring
    if let Some(h) = &c.head {
        let new = added(c.base.as_deref().unwrap_or(""), h);
        if new.iter().any(|l| secret_material(l)) {
            bobby(&mut out, path, "adds what looks like secret material".into());
        } else if new.iter().any(|l| l.contains("op://")) {
            out.push(Hit {
                class: Class::SecretRef,
                path: path.into(),
                why: "adds op:// references".into(),
            });
        }
    } else if !deleted {
        bobby(&mut out, path, "head content unreadable".into());
        return out;
    }
    // the lists first: some live under a rule directory (.github, lobby-seats)
    if authority_list(path) {
        match (&c.base, &c.head) {
            (Some(b), Some(h)) if only_removes(b, h) => {
                let gone = added(h, b);
                if gone.iter().any(|l| bobbys(l)) {
                    bobby(&mut out, path, "removes a line that names Bobby".into());
                } else {
                    out.push(Hit {
                        class: Class::AuthorityNarrowing,
                        path: path.into(),
                        why: format!("only removes {} line(s)", gone.len()),
                    });
                }
            }
            (_, None) => bobby(&mut out, path, "deletes an authority list".into()),
            _ => bobby(&mut out, path, "widens or rewrites an authority list".into()),
        }
    } else if let Some(why) = rule_file(path) {
        bobby(&mut out, path, why.into());
    } else if path == "flake.lock" {
        match (&c.base, &c.head) {
            (Some(b), Some(h)) => flake_lock(p, path, b, h, clk, &mut out),
            _ => bobby(&mut out, path, "flake.lock added or deleted".into()),
        }
    } else if path == "flake.nix" {
        match (&c.base, &c.head) {
            (Some(b), Some(h)) => flake_nix(p, path, b, h, moved_own, &mut out),
            _ => bobby(&mut out, path, "flake.nix added or deleted".into()),
        }
    } else if path.starts_with("pins/") && path.ends_with(".json") {
        match &c.head {
            Some(h) => pin_json(p, path, c.base.as_deref(), h, &mut out),
            None => bobby(&mut out, path, "deletes a pin".into()),
        }
    }
    out
}

/// The classes of a whole run (sorted, deduplicated).
pub fn classify_all(p: &Policy, changes: &[Change], clk: Clock) -> Vec<Hit> {
    let moved = moved_own_nodes(p, changes);
    let mut v: Vec<Hit> = changes
        .iter()
        .flat_map(|c| classify_in(p, c, clk, &moved))
        .collect();
    v.sort();
    v.dedup();
    v
}

/// The run's changes, read from the local repo: `git diff -M --name-status base head`, and each
/// file's text at both ends.
pub fn changes(repo: &std::path::Path, base: &str, head: &str) -> Result<Vec<Change>> {
    // the pinned git, sealed: none of the caller's environment, no system or global configuration
    let home = crate::cli::account_home()?;
    // and the repository's own configuration checked first, with git_guard::args over it (a diff
    // or show would run a textconv, an external diff or an attributes filter it names)
    cake_core::git_guard::check_caller_repo(repo, &home)?;
    let git = |a: &[&str]| -> Result<std::process::Output> {
        Ok(cake_core::pinned_tools::sealed_git(&home)?
            .args(cake_core::git_guard::args(cake_core::git_guard::Reach::Https)?)
            .arg("-C")
            .arg(repo)
            .args(a)
            .stdin(std::process::Stdio::null())
            .output()?)
    };
    for s in [base, head] {
        if !git(&["cat-file", "-e", &format!("{s}^{{commit}}")])?.status.success() {
            bail!("{s} is not in {} (fetch it); nothing lands unclassified", repo.display());
        }
    }
    let o = git(&["diff", "-M", "--name-status", "-z", base, head])?;
    if !o.status.success() {
        bail!("git diff {base} {head}: {}", cake_core::seal::redact(&String::from_utf8_lossy(&o.stderr)));
    }
    let show = |sha: &str, p: &str| -> Option<String> {
        let o = git(&["show", &format!("{sha}:{p}")]).ok()?;
        o.status
            .success()
            .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let raw = String::from_utf8_lossy(&o.stdout).into_owned();
    let mut f = raw.split('\0').filter(|s| !s.is_empty());
    let mut out = vec![];
    while let Some(st) = f.next() {
        let Some(status) = st.chars().next() else {
            bail!("git diff {base} {head}: an empty status; nothing lands unclassified");
        };
        let (old, path) = if matches!(status, 'R' | 'C') {
            let o = f.next().unwrap_or("").to_string();
            (Some(o), f.next().unwrap_or("").to_string())
        } else {
            (None, f.next().unwrap_or("").to_string())
        };
        if path.is_empty() || old.as_deref() == Some("") {
            bail!("git diff {base} {head}: status {st:?} without a path (output cut short?); nothing lands unclassified");
        }
        let base_path = old.clone().unwrap_or_else(|| path.clone());
        let base_text = if status == 'A' { None } else { show(base, &base_path) };
        if status != 'A' && base_text.is_none() {
            bail!("cannot read {base_path} at {base}; nothing lands unclassified");
        }
        out.push(Change {
            status,
            base: base_text,
            head: if status == 'D' { None } else { show(head, &path) },
            old_path: old,
            path,
        });
    }
    Ok(out)
}

/// Unix seconds from GitHub's `YYYY-MM-DDTHH:MM:SSZ`.
pub fn unix(ts: &str) -> Option<u64> {
    let b = ts.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| ts.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (hh, mm, ss) = (n(11..13)?, n(14..16)?, n(17..19)?);
    // days from civil (Howard Hinnant)
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    u64::try_from(days * 86400 + hh * 3600 + mm * 60 + ss).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pol(extra: &[&str]) -> Policy {
        let mut p = Policy::compiled().unwrap();
        for c in ["own-pin", "upstream-pin", "authority-narrowing", "secret-ref"] {
            p.approvers
                .entry(c.into())
                .or_default()
                .extend(extra.iter().map(|s| s.to_string()));
        }
        p
    }
    #[test]
    fn a_repo_is_covered_however_its_name_is_cased() {
        let p = Policy::compiled().unwrap();
        assert!(p.covers("bdelanghe/home"));
        assert!(p.covers("BDelanghe/Home"));
        assert!(!p.covers("bdelanghe/home-2"));
        assert!(!p.covers("o/r"));
    }

    const BG: &str = "claude-break-glass";
    const CLK: Clock = Clock {
        eval_green_at: Some(1_000_000),
        now: 1_000_000 + 3 * 3600,
    };
    const FRESH: Clock = Clock {
        eval_green_at: Some(1_000_000),
        now: 1_000_000 + 600,
    };

    fn m(path: &str, base: &str, head: &str) -> Change {
        Change {
            status: 'M',
            path: path.into(),
            old_path: None,
            base: Some(base.into()),
            head: Some(head.into()),
        }
    }
    fn may(p: &Policy, c: &Change, clk: Clock, who: &str) -> bool {
        let h = classify_all(p, std::slice::from_ref(c), clk);
        assert!(!h.is_empty(), "{c:?} should be classified");
        p.required(&h).contains(who)
    }

    fn lock(nodes: Value) -> String {
        serde_json::json!({"version": 7, "root": "root", "nodes": nodes}).to_string()
    }
    fn gh(owner: &str, repo: &str, rev: &str, lm: u64) -> Value {
        serde_json::json!({"locked": {"type": "github", "owner": owner, "repo": repo, "rev": rev, "narHash": format!("sha256-{rev}"), "lastModified": lm}, "original": {"type": "github", "owner": owner, "repo": repo}})
    }
    fn root(inputs: Value) -> Value {
        serde_json::json!({"inputs": inputs})
    }

    #[test]
    fn the_compiled_policy_delegates_the_four_classes_to_break_glass_only() {
        let p = Policy::compiled().unwrap();
        assert_eq!(p.repos, vec!["bdelanghe/home"]);
        for c in [
            Class::OwnPin,
            Class::UpstreamPin,
            Class::AuthorityNarrowing,
            Class::SecretRef,
        ] {
            assert_eq!(
                p.allowed(c),
                BTreeSet::from([BOBBY.to_string(), BG.to_string()]),
                "{c:?}"
            );
        }
        assert_eq!(
            p.allowed(Class::BobbyOnly),
            BTreeSet::from([BOBBY.to_string()])
        );
        assert_eq!(p.signers(), vec![BOBBY.to_string(), BG.to_string()]);
    }

    #[test]
    fn a_policy_cannot_delegate_bobby_only_or_an_unknown_class() {
        let t = "repos=[]\nown_owners=[]\nsoak_hours=2\n[approvers]\nbobby-only=[\"claude-break-glass\"]\n";
        assert!(Policy::parse(t).is_err());
        let t = "repos=[]\nown_owners=[]\nsoak_hours=2\n[approvers]\nown-pins=[\"x\"]\n";
        assert!(Policy::parse(t).is_err());
    }

    #[test]
    fn own_pin_json_is_delegable_a_foreign_or_repointed_one_is_not() {
        let p = pol(&[BG]);
        let b = r#"{"repo": "https://github.com/empathic/clax", "ref": "wip/bdelanghe", "rev": "aaa"}"#;
        let h = r#"{"repo": "https://github.com/empathic/clax", "ref": "wip/bdelanghe", "rev": "bbb"}"#;
        assert!(may(&p, &m("pins/empathic/clax.json", b, h), CLK, BG));
        let fork = r#"{"repo": "https://github.com/someone/clax", "ref": "wip/bdelanghe", "rev": "bbb"}"#;
        assert!(!may(&p, &m("pins/empathic/clax.json", b, fork), CLK, BG));
        let other_ref = r#"{"repo": "https://github.com/empathic/clax", "ref": "main", "rev": "bbb"}"#;
        assert!(!may(&p, &m("pins/empathic/clax.json", b, other_ref), CLK, BG));
        // pin code is never a pin
        assert!(!may(&p, &m("pins/empathic/default.nix", "a\n", "b\n"), CLK, BG));
        // and bobby may always
        assert!(may(&p, &m("pins/empathic/clax.json", b, fork), CLK, BOBBY));
    }

    #[test]
    fn own_lock_node_lands_on_its_own_upstream_waits_for_the_soak() {
        let p = pol(&[BG]);
        let b = lock(serde_json::json!({"root": root(serde_json::json!({"cake": "cake", "nixpkgs": "nixpkgs"})), "cake": gh("bdelanghe", "cake", "a", 1), "nixpkgs": gh("NixOS", "nixpkgs", "a", 1)}));
        let own = lock(serde_json::json!({"root": root(serde_json::json!({"cake": "cake", "nixpkgs": "nixpkgs"})), "cake": gh("bdelanghe", "cake", "b", 2), "nixpkgs": gh("NixOS", "nixpkgs", "a", 1)}));
        assert!(may(&p, &m("flake.lock", &b, &own), FRESH, BG));
        let up = lock(serde_json::json!({"root": root(serde_json::json!({"cake": "cake", "nixpkgs": "nixpkgs"})), "cake": gh("bdelanghe", "cake", "a", 1), "nixpkgs": gh("NixOS", "nixpkgs", "b", 2)}));
        assert!(!may(&p, &m("flake.lock", &b, &up), FRESH, BG), "not soaked");
        assert!(
            !may(&p, &m("flake.lock", &b, &up), Clock { eval_green_at: None, now: 9 }, BG),
            "eval never green"
        );
        assert!(may(&p, &m("flake.lock", &b, &up), CLK, BG), "soaked");
        let h = classify_all(&p, &[m("flake.lock", &b, &up)], CLK);
        assert!(h.iter().all(|h| h.class == Class::UpstreamPin), "{h:?}");
    }

    #[test]
    fn a_lock_node_pointed_at_a_fork_new_or_backwards_is_bobbys() {
        let p = pol(&[BG]);
        let b = lock(serde_json::json!({"root": root(serde_json::json!({"nixpkgs": "nixpkgs"})), "nixpkgs": gh("NixOS", "nixpkgs", "a", 5)}));
        let fork = lock(serde_json::json!({"root": root(serde_json::json!({"nixpkgs": "nixpkgs"})), "nixpkgs": gh("evil", "nixpkgs", "b", 6)}));
        assert!(!may(&p, &m("flake.lock", &b, &fork), CLK, BG));
        let back = lock(serde_json::json!({"root": root(serde_json::json!({"nixpkgs": "nixpkgs"})), "nixpkgs": gh("NixOS", "nixpkgs", "b", 4)}));
        assert!(!may(&p, &m("flake.lock", &b, &back), CLK, BG));
        let newin = lock(serde_json::json!({"root": root(serde_json::json!({"nixpkgs": "nixpkgs", "x": "x"})), "nixpkgs": gh("NixOS", "nixpkgs", "a", 5), "x": gh("stranger", "x", "a", 1)}));
        assert!(!may(&p, &m("flake.lock", &b, &newin), CLK, BG));
        let newown = lock(serde_json::json!({"root": root(serde_json::json!({"nixpkgs": "nixpkgs", "x": "x"})), "nixpkgs": gh("NixOS", "nixpkgs", "a", 5), "x": gh("bdelanghe", "x", "a", 1)}));
        assert!(may(&p, &m("flake.lock", &b, &newown), FRESH, BG));
        assert!(!may(&p, &m("flake.lock", &b, "not json"), CLK, BG));
    }

    #[test]
    fn flake_nix_only_url_lines_to_our_owners() {
        let p = pol(&[BG]);
        let b = "{\n  inputs.cake.url = \"github:bdelanghe/cake\";\n  outputs = x: x;\n}\n";
        let ok = "{\n  inputs.cake.url = \"github:bdelanghe/cake/feat\";\n  outputs = x: x;\n}\n";
        assert!(may(&p, &m("flake.nix", b, ok), CLK, BG));
        let fork = "{\n  inputs.cake.url = \"github:evil/cake\";\n  outputs = x: x;\n}\n";
        assert!(!may(&p, &m("flake.nix", b, fork), CLK, BG));
        let code = "{\n  inputs.cake.url = \"github:bdelanghe/cake\";\n  outputs = x: builtins.exec x;\n}\n";
        assert!(!may(&p, &m("flake.nix", b, code), CLK, BG));
    }

    #[test]
    fn a_malformed_pin_line_is_refused_naming_the_line_not_ignored() {
        let p = pol(&[BG]);
        let nix = |h: &str| format!("{{\n  FOLD_CORE_WASM_SHA256 = \"{h}\";\n}}\n");
        let lk = |rev: &str, lm: u64| {
            lock(serde_json::json!({"root": root(serde_json::json!({"fold-core": "fold-core"})), "fold-core": gh("bdelanghe", "fold-core", rev, lm)}))
        };
        // the own node moves, so a well-formed replacement would be delegable; a bad hash is not
        let v = vec![
            m("flake.nix", &nix(&"1".repeat(64)), &nix("not-a-hash")),
            m("flake.lock", &lk("a", 1), &lk("b", 2)),
        ];
        let h = classify_all(&p, &v, FRESH);
        assert!(!p.required(&h).contains(BG), "{h:?}");
        assert!(
            h.iter().any(|x| x.class == Class::BobbyOnly && x.why.contains("not-a-hash")),
            "the refusal names the line: {h:?}"
        );
    }

    #[test]
    fn an_own_artifact_hash_line_moves_with_its_own_lock_node_only() {
        let p = pol(&[BG]);
        let (h1, h2) = ("1".repeat(64), "2".repeat(64));
        let nix = |h: &str, extra: &str| {
            format!("{{\n  FOLD_CORE_WASM = \"x\";\n  FOLD_CORE_WASM_SHA256 = \"{h}\";\n{extra}}}\n")
        };
        let lk = |rev: &str, lm: u64| {
            lock(serde_json::json!({"root": root(serde_json::json!({"fold-core": "fold-core", "nixpkgs": "nixpkgs"})), "fold-core": gh("bdelanghe", "fold-core", rev, lm), "nixpkgs": gh("NixOS", "nixpkgs", "a", 1)}))
        };
        let run = |nb: &str, nh: &str, moves: bool| {
            let mut v = vec![m("flake.nix", nb, nh)];
            if moves {
                v.push(m("flake.lock", &lk("a", 1), &lk("b", 2)));
            }
            let h = classify_all(&p, &v, FRESH);
            (p.required(&h).contains(BG), h)
        };
        // fold-core moves in the same run: its hash line is an own pin
        let (ok, h) = run(&nix(&h1, ""), &nix(&h2, ""), true);
        assert!(ok, "{h:?}");
        assert!(h.iter().any(|x| x.path == "flake.nix" && x.class == Class::OwnPin));
        // the same line without its node moving is Bobby's
        assert!(!run(&nix(&h1, ""), &nix(&h2, ""), false).0);
        // an unrelated flake.nix line beside it stays Bobby's
        assert!(!run(&nix(&h1, "  x = 1;\n"), &nix(&h2, "  x = 2;\n"), true).0);
        // a hash line for an input that does not move (or is not ours) is Bobby's
        let other = |h: &str| format!("{{\n  NIXPKGS_SHA256 = \"{h}\";\n}}\n");
        assert!(!run(&other(&h1), &other(&h2), true).0);
        // a NEW hash line (no line it replaces) is Bobby's
        assert!(!run("{\n}\n", &nix(&h2, ""), true).0);
        // not a hash value
        assert!(!run(&nix(&h1, ""), &nix("${builtins.exec 1}", ""), true).0);
    }

    #[test]
    fn narrowing_an_authority_list_is_delegable_widening_is_refused() {
        let p = pol(&[BG]);
        let b = "{\n  \"a\": \"k1\",\n  \"b\": \"k2\",\n  \"c\": \"k3\"\n}\n";
        let narrowed = "{\n  \"a\": \"k1\",\n  \"c\": \"k3\"\n}\n";
        assert!(may(&p, &m("lobby-seats/chitin-keys.json", b, narrowed), CLK, BG));
        // removing the last entry moves a trailing comma: still only a removal
        let last = "{\n  \"a\": \"k1\",\n  \"b\": \"k2\"\n}\n";
        assert!(may(&p, &m("lobby-seats/chitin-keys.json", b, last), CLK, BG));
        // THE WIDENING: a new key (or a changed one, or a reorder) is Bobby's alone
        let widened = "{\n  \"a\": \"k1\",\n  \"b\": \"k2\",\n  \"c\": \"k3\",\n  \"claude-break-glass\": \"k4\"\n}\n";
        let wc = m("lobby-seats/chitin-keys.json", b, widened);
        assert!(!may(&p, &wc, CLK, BG));
        assert!(may(&p, &wc, CLK, BOBBY));
        // the same list under home's new directory name
        assert!(!may(&p, &m("seat-contracts/chitin-keys.json", b, widened), CLK, BG));
        assert!(may(&p, &m("seat-contracts/chitin-keys.json", b, narrowed), CLK, BG));
        let changed = "{\n  \"a\": \"k1\",\n  \"b\": \"kX\",\n  \"c\": \"k3\"\n}\n";
        assert!(!may(&p, &m("lobby-seats/chitin-keys.json", b, changed), CLK, BG));
        let grants = "{\"holders\": [\n  \"x\",\n  \"y\"\n]}\n";
        let more = "{\"holders\": [\n  \"x\",\n  \"y\",\n  \"z\"\n]}\n";
        assert!(!may(&p, &m("programs/perm-brokers/declared-grants.json", grants, more), CLK, BG));
        let revs = "aaa\nbbb\n";
        assert!(!may(&p, &m(".github/reviewed-lobby-revs", revs, "aaa\nbbb\nccc\n"), CLK, BG));
        assert!(may(&p, &m(".github/reviewed-lobby-revs", revs, "aaa\n"), CLK, BG));
    }

    #[test]
    fn a_narrowing_never_removes_bobby_and_never_deletes_the_list() {
        let p = pol(&[BG]);
        let b = "{\n  bobby = \"KEY\";\n  x = \"k\";\n}\n";
        let no_bobby = "{\n  x = \"k\";\n}\n";
        assert!(!may(&p, &m("hosts/chitin-pubkeys.nix", b, no_bobby), CLK, BG));
        let d = Change {
            status: 'D',
            path: "programs/perm-brokers/declared-grants.json".into(),
            old_path: None,
            base: Some("{}".into()),
            head: None,
        };
        assert!(!may(&p, &d, CLK, BG));
    }

    #[test]
    fn rule_files_are_bobbys_in_either_direction() {
        let p = pol(&[BG]);
        for f in [
            ".github/rulesets/main.json",
            ".github/workflows-nix/run/auto-merge-decide.sh",
            "lobby-seats/chitin-inbox-deny.nix",
            "lobby-seats/charters/x.md",
            "seat-contracts/chitin-inbox-deny.nix",
            "seat-contracts/charters/x.md",
            "programs/approvals/approvals.ts",
            "programs/chitin-inbox.nix",
            "programs/credential-store/store.sh",
        ] {
            assert!(!may(&p, &m(f, "a\nb\n", "a\n"), CLK, BG), "{f} narrowed");
            assert!(!may(&p, &m(f, "a\n", "a\nb\n"), CLK, BG), "{f} widened");
        }
        let r = Change {
            status: 'R',
            path: "programs/whatever.json".into(),
            old_path: Some("programs/perm-brokers/declared-grants.json".into()),
            base: Some("{}".into()),
            head: Some("{}".into()),
        };
        assert!(!may(&p, &r, CLK, BG));
    }

    #[test]
    fn op_refs_are_wiring_secret_material_is_bobbys() {
        let p = pol(&[BG]);
        let c = m("programs/changelist.nix", "a\n", "a\ntoken = \"op://Fleet/x/credential\";\n");
        assert!(may(&p, &c, CLK, BG));
        for s in [
            "k = \"ghp_0123456789abcdef\";",
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "aws = \"AKIAABCDEFGHIJKLMNOP\";",
            "AGE-SECRET-KEY-1XYZ",
        ] {
            let c = m("programs/x.nix", "a\n", &format!("a\n{s}\n"));
            assert!(!may(&p, &c, CLK, BG), "{s}");
        }
    }

    #[test]
    fn ordinary_files_are_unclassified_and_classes_intersect() {
        let p = pol(&[BG]);
        assert!(classify_all(&p, &[m("programs/foo.nix", "a\n", "b\n")], CLK).is_empty());
        let hits = classify_all(
            &p,
            &[
                m("pins/empathic/clax.json", r#"{"repo":"https://github.com/empathic/clax","ref":"r"}"#, r#"{"repo":"https://github.com/empathic/clax","ref":"r","rev":"x"}"#),
                m(".github/rulesets/main.json", "a\n", "b\n"),
            ],
            CLK,
        );
        assert_eq!(p.required(&hits), BTreeSet::from([BOBBY.to_string()]));
    }

    #[test]
    fn github_times_parse() {
        assert_eq!(unix("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix("2026-11-10T02:05:00Z"), Some(1_794_276_300));
        assert_eq!(unix("nope"), None);
    }

    #[test]
    fn url_owner_reads_only_a_github_host() {
        for (u, want) in [
            ("github:empathic/clax", Some("empathic")),
            ("https://github.com/empathic/clax", Some("empathic")),
            ("git+https://github.com/empathic/clax?ref=main", Some("empathic")),
            ("git+ssh://git@github.com/empathic/clax", Some("empathic")),
            ("git@github.com:empathic/clax", Some("empathic")),
            // another host naming github.com in its path, query or name is not github
            ("https://evil.example/github.com/empathic/clax", None),
            ("https://evil.example/x?u=github.com/empathic/clax", None),
            ("https://github.com.evil.example/empathic/clax", None),
            ("https://notgithub.com/empathic/clax", None),
            ("git@evil.example:github.com:empathic/clax", None),
            // the authority ends at `?` or `#`: userinfo after it is not a host
            ("https://evil.example?@github.com/empathic/clax", None),
            ("https://evil.example#@github.com/empathic/clax", None),
            ("https://github.com/empathic", None),
        ] {
            assert_eq!(url_owner(u).as_deref(), want, "{u}");
        }
    }

    #[test]
    fn a_pin_on_another_host_is_not_our_own_pin() {
        let p = pol(&[BG]);
        let b = r#"{"repo": "https://evil.example/github.com/empathic/clax", "ref": "wip/bdelanghe", "rev": "aaa"}"#;
        let h = r#"{"repo": "https://evil.example/github.com/empathic/clax", "ref": "wip/bdelanghe", "rev": "bbb"}"#;
        assert!(!may(&p, &m("pins/empathic/clax.json", b, h), CLK, BG));
    }
}
