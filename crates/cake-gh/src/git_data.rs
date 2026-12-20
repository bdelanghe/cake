//! Push one commit to a branch over GitHub's API, with no git and no gh (bobby, 2026-12-15: "cake
//! sure should push the branch, not with git or gh").
//!
//! The commit is made on GitHub from its parts (`POST /repos/{repo}/git/commits`: tree, parents,
//! message, author and committer with their exact dates and offsets, no signature), so GitHub
//! computes the same commit id only when every byte matches: [`push_commit`] refuses unless the
//! id GitHub returns is the one asked for and GitHub calls it `unsigned`. The branch then moves by
//! one compare-and-swap (GraphQL `updateRefs`, `beforeOid` the lease), which GitHub refuses when
//! the branch is no longer the lease. REST `PATCH git/refs` has no compare-and-swap, so it is
//! never used. The old tip is kept first on a ref of its own (`POST git/refs`, which deletes
//! nothing), and the branch is read back afterwards.
//!
//! Every call goes through a [`Client`]. For a push with no gh process the client's base is the
//! cake hub's loopback listener (`cake hub proxy --listen`), which forwards in-process under the
//! hub's token and counts each call against the shared budget; a test's base is a fakehub.

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use crate::Request;
use crate::client::Client;

/// One side of a commit: the name, the email, and the date in ISO 8601 with the commit's own
/// offset (`2026-12-15T10:00:00+01:00`), so GitHub writes the same `<unix> +0100` git wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub name: String,
    pub email: String,
    pub date: String,
}

/// A commit object's parts, as `git cat-file -p` shows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitParts {
    pub tree: String,
    pub parents: Vec<String>,
    pub author: Person,
    pub committer: Person,
    /// everything after the blank line that ends the header, byte for byte
    pub message: String,
    /// the header has a `gpgsig` (or `gpgsig-sha256`) line
    pub signed: bool,
    /// header lines other than tree, parent, author, committer and gpgsig (`encoding`, `mergetag`):
    /// GitHub's create-commit cannot write them, so a commit with any is refused
    pub other_headers: Vec<String>,
}

/// Parse a raw commit object (the bytes `git cat-file commit <sha>` prints).
pub fn parse_commit(raw: &str) -> Result<CommitParts> {
    let (head, message) = raw
        .split_once("\n\n")
        .map(|(h, m)| (h, m.to_string()))
        .unwrap_or((raw.trim_end_matches('\n'), String::new()));
    let (mut tree, mut parents, mut author, mut committer) = (None, vec![], None, None);
    let (mut signed, mut other) = (false, vec![]);
    for line in head.lines() {
        if line.starts_with(' ') {
            // a continuation of the header line above (a signature's body): already counted
            continue;
        }
        let (k, v) = line.split_once(' ').unwrap_or((line, ""));
        match k {
            "tree" => tree = Some(v.to_string()),
            "parent" => parents.push(v.to_string()),
            "author" => author = Some(person(v)?),
            "committer" => committer = Some(person(v)?),
            "gpgsig" | "gpgsig-sha256" => signed = true,
            _ => other.push(k.to_string()),
        }
    }
    Ok(CommitParts {
        tree: tree.ok_or_else(|| anyhow!("the commit has no tree line"))?,
        parents,
        author: author.ok_or_else(|| anyhow!("the commit has no author line"))?,
        committer: committer.ok_or_else(|| anyhow!("the commit has no committer line"))?,
        message,
        signed,
        other_headers: other,
    })
}

/// `Name <email> 1765790000 +0100` → a [`Person`] with an ISO 8601 date at that offset.
fn person(v: &str) -> Result<Person> {
    let bad = || anyhow!("not an author or committer line: {v:?}");
    let (name, rest) = v.split_once(" <").ok_or_else(bad)?;
    let (email, when) = rest.split_once("> ").ok_or_else(bad)?;
    let (secs, tz) = when.split_once(' ').ok_or_else(bad)?;
    let secs: i64 = secs.parse().map_err(|_| bad())?;
    Ok(Person {
        name: name.to_string(),
        email: email.to_string(),
        date: iso(secs, tz).ok_or_else(bad)?,
    })
}

/// Unix seconds and a git offset (`+0100`) → `YYYY-MM-DDTHH:MM:SS+01:00`, the local time there.
fn iso(secs: i64, tz: &str) -> Option<String> {
    let b = tz.as_bytes();
    if b.len() != 5 || !(b[0] == b'+' || b[0] == b'-') || !tz[1..].bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (hh, mm): (i64, i64) = (tz[1..3].parse().ok()?, tz[3..5].parse().ok()?);
    let off = (hh * 3600 + mm * 60) * if b[0] == b'-' { -1 } else { 1 };
    let local = secs + off;
    let (days, rem) = (local.div_euclid(86_400), local.rem_euclid(86_400));
    let (y, m, d) = civil(days);
    Some(format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}{}{}:{}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        &tz[..1],
        &tz[1..3],
        &tz[3..5]
    ))
}

/// Days since 1970-01-01 → (year, month, day), proleptic Gregorian (Howard Hinnant's algorithm).
fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Days since 1970-01-01 of (year, month, day): the inverse of [`civil`].
fn days_of(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `YYYY-MM-DDTHH:MM:SS+HH:MM` (or `Z`) → git's `<unix> +HHMM`.
pub fn git_date(iso: &str) -> Option<String> {
    let num = |a: usize, b: usize| iso.get(a..b).filter(|t| t.bytes().all(|c| c.is_ascii_digit()))?.parse::<i64>().ok();
    let shape = iso.len() >= 20 && iso.as_bytes()[4] == b'-' && iso.as_bytes()[10] == b'T';
    if !shape {
        return None;
    }
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, s) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    let tz = &iso[19..];
    let (sign, th, tm) = if tz == "Z" {
        ('+', 0, 0)
    } else {
        let b = tz.as_bytes();
        if tz.len() != 6 || b[3] != b':' || !(b[0] == b'+' || b[0] == b'-') {
            return None;
        }
        (b[0] as char, num(20, 22)?, num(23, 25)?)
    };
    let local = days_of(y, mo as u32, d as u32) * 86_400 + h * 3600 + mi * 60 + s;
    let off = (th * 3600 + tm * 60) * if sign == '-' { -1 } else { 1 };
    Some(format!("{} {sign}{th:02}{tm:02}", local - off))
}

/// The raw commit object `parts` make (no signature), as git and GitHub hash it.
pub fn raw_commit(parts: &CommitParts) -> Result<String> {
    let line = |k: &str, p: &Person| -> Result<String> {
        let d = git_date(&p.date).ok_or_else(|| anyhow!("{k} date {:?} is not ISO 8601 with an offset", p.date))?;
        Ok(format!("{k} {} <{}> {d}\n", p.name, p.email))
    };
    let mut raw = format!("tree {}\n", parts.tree);
    for p in &parts.parents {
        raw += &format!("parent {p}\n");
    }
    raw += &line("author", &parts.author)?;
    raw += &line("committer", &parts.committer)?;
    raw += "\n";
    raw += &parts.message;
    Ok(raw)
}

/// The commit id (SHA-1) of `parts` without a signature.
pub fn commit_id(parts: &CommitParts) -> Result<String> {
    let raw = raw_commit(parts)?;
    let mut obj = format!("commit {}\0", raw.len()).into_bytes();
    obj.extend_from_slice(raw.as_bytes());
    Ok(sha1_hex(&obj))
}

/// SHA-1, for git object ids only (git's own hash; nothing here relies on it for security).
fn sha1_hex(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for (i, b) in chunk.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

fn send(c: &Client, method: &str, path: String, body: Value) -> Result<(u16, Value)> {
    c.send(&Request {
        method: method.into(),
        path,
        body,
        slice: None,
    })
}

/// A GET that refuses a hub's stale answer whatever `c` was made with
/// ([`Client::send_fresh`]): a read a push stands on.
fn get_fresh(c: &Client, path: String) -> Result<(u16, Value)> {
    c.send_fresh(&Request {
        method: "GET".into(),
        path,
        body: Value::Null,
        slice: None,
    })
}

fn sha_of(v: &Value, at: &str) -> Option<String> {
    v.pointer(at).and_then(Value::as_str).map(str::to_string)
}

/// `name` without its `refs/`, when it is a full ref name git would take: the part after
/// `refs/heads/` of a branch, the part after `refs/` of any other ref ([`is_branch_name`]), and no
/// ref nested in a branch (`refs/heads/refs/…`, which reads as one ref and is written as another).
/// Every ref cake reads or writes on GitHub is held to it before anything is sent.
fn ref_name<'a>(repo: &str, name: &'a str) -> Result<&'a str> {
    let short = name
        .strip_prefix("refs/")
        .ok_or_else(|| anyhow!("{name} is not a full ref name"))?;
    let rest = name.strip_prefix("refs/heads/").unwrap_or(short);
    if !is_branch_name(rest) || rest.starts_with("refs/") {
        bail!("`{name}` is not a ref name git would take, so {repo} was not asked for it");
    }
    Ok(short)
}

/// The object a ref names now (`refs/heads/x` or any `refs/…`), `None` when there is no such ref.
/// The answer is held to what a push may stand on:
///
/// - a ref that is there answers 200 with exactly that ref, at a full object id (forty lowercase
///   hex digits); a branch (`refs/heads/…`) must also name an object of type `commit`. Anything
///   else is an error, never an id;
/// - a ref that is not there answers 404, and then `git/matching-refs` must answer 200 with a
///   list in which every entry is a ref under the name asked for, other than it, at a full
///   object id. An entry that is not that (no name, another prefix, a short or missing id) is an
///   error: a list cake cannot read does not say the ref is absent.
pub fn ref_commit(c: &Client, repo: &str, name: &str) -> Result<Option<String>> {
    let short = ref_name(repo, name)?;
    let encoded = short
        .split('/')
        .map(crate::read::enc)
        .collect::<Vec<_>>()
        .join("/");
    let get = |endpoint: &str| {
        c.send_fresh_to(
            &Request {
                method: "GET".into(),
                path: format!("/repos/{repo}/git/{endpoint}/{encoded}"),
                body: Value::Null,
                slice: None,
            },
            true,
        )
    };
    // a branch is at a commit; another ref (an annotated tag) may name another object
    let branch = name.starts_with("refs/heads/");
    let full_id = |entry: &Value| -> Option<String> {
        entry["object"]["sha"]
            .as_str()
            .filter(|sha| cake_core::seal::is_full_id(sha))
            .map(str::to_string)
    };
    let (s, v) = get("ref")?;
    match s {
        // GitHub also answers 404 for repositories the caller cannot read. A matching-refs
        // query uses the same Contents permission and answers 200 even with zero matches.
        404 => match get("matching-refs")? {
            (200, Value::Array(refs))
                if refs.iter().all(|r| {
                    r["ref"]
                        .as_str()
                        .is_some_and(|found| found != name && found.starts_with(name))
                        && full_id(r).is_some()
                }) =>
            {
                Ok(None)
            }
            (200, _) => bail!(
                "GET git/matching-refs/{short} on {repo} could not confirm that {name} is absent"
            ),
            (status, _) => {
                bail!("GET git/ref/{short} on {repo} -> 404, and git/matching-refs -> {status}")
            }
        },
        200 => {
            let commit = !branch || v["object"]["type"].as_str() == Some("commit");
            match (v["ref"].as_str(), full_id(&v)) {
                // `git/ref` names the ref exactly (`git/refs` would match a prefix)
                (Some(r), Some(sha)) if r == name && commit => Ok(Some(sha)),
                _ => bail!(
                    "GET git/ref/{short} on {repo} did not answer with that ref at a full object id"
                ),
            }
        }
        _ => bail!("GET git/ref/{short} on {repo} -> {s}"),
    }
}

/// Whether `b` is a branch name as git writes one (`git check-ref-format`'s rules for the part
/// after `refs/heads/`): not empty, not `@` or `HEAD`, no leading `-`, no empty part (a leading,
/// trailing or doubled `/`), no part that starts with `.` or ends with `.lock`, no `..` or `@{`,
/// no trailing `.`, and no space, control character, `~`, `^`, `:`, `?`, `*`, `[` or `\`.
pub fn is_branch_name(b: &str) -> bool {
    !b.is_empty()
        && b != "@"
        && b != "HEAD"
        && !b.starts_with('-')
        && !b.starts_with('/')
        && !b.ends_with('/')
        && !b.ends_with('.')
        && !b.contains("..")
        && !b.contains("//")
        && !b.contains("@{")
        && !b
            .chars()
            .any(|c| c.is_ascii_control() || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
        && b.split('/')
            .all(|part| !part.starts_with('.') && !part.ends_with(".lock"))
}

/// The commit the branch `branch` (no `refs/heads/`) is at now, `None` when the repository has
/// no such branch: [`ref_commit`] of `refs/heads/<branch>`, asked only when `branch` is a branch
/// name ([`is_branch_name`]). Make `c` with [`Client::require_fresh`] to refuse a hub's stale
/// fallback.
pub fn branch_commit(c: &Client, repo: &str, branch: &str) -> Result<Option<String>> {
    if !is_branch_name(branch) {
        bail!("`{branch}` is not a branch name, so {repo} was not asked for it");
    }
    ref_commit(c, repo, &format!("refs/heads/{branch}"))
}

/// A commit's tree and parents, as GitHub has it.
pub fn commit_tree(c: &Client, repo: &str, sha: &str) -> Result<(String, Vec<String>)> {
    let (s, v) = get_fresh(c, format!("/repos/{repo}/git/commits/{sha}"))?;
    if s != 200 {
        bail!("GitHub has no commit {sha} in {repo} (GET git/commits -> {s})");
    }
    let tree = sha_of(&v, "/tree/sha").ok_or_else(|| anyhow!("commit {sha} has no tree in GitHub's answer"))?;
    let parents = v["parents"]
        .as_array()
        .map(|a| a.iter().filter_map(|p| sha_of(p, "/sha")).collect())
        .unwrap_or_default();
    Ok((tree, parents))
}

/// The repository's GraphQL node id and default branch (`GET /repos/{repo}`).
pub fn repository(c: &Client, repo: &str) -> Result<(String, String)> {
    let (s, v) = get_fresh(c, format!("/repos/{repo}"))?;
    if s != 200 {
        bail!("GET /repos/{repo} -> {s}");
    }
    if let Some(full) = v["full_name"].as_str()
        && !full.eq_ignore_ascii_case(repo)
    {
        bail!("GitHub answers for {repo} with {full} (renamed or transferred): the order names {repo}, so nothing is pushed");
    }
    match (v["node_id"].as_str(), v["default_branch"].as_str()) {
        (Some(id), Some(b)) if !id.is_empty() && !b.is_empty() => Ok((id.into(), b.into())),
        _ => bail!("GitHub's answer for {repo} has no node_id or default_branch"),
    }
}

fn who(p: &Person) -> Value {
    json!({ "name": p.name, "email": p.email, "date": p.date })
}

/// Make the commit `want` on GitHub from `parts` (no signature); refuse unless GitHub's id is
/// `want` and GitHub calls it unsigned.
pub fn create_commit(c: &Client, repo: &str, want: &str, parts: &CommitParts) -> Result<()> {
    if parts.signed {
        bail!("the commit {want} is signed (a gpgsig header): the one wip commit is unsigned, so nothing is pushed");
    }
    if !parts.other_headers.is_empty() {
        bail!(
            "the commit {want} has headers GitHub's API cannot write ({}), so GitHub would make another commit; nothing is pushed",
            parts.other_headers.join(", ")
        );
    }
    let body = json!({
        "message": parts.message,
        "tree": parts.tree,
        "parents": parts.parents,
        "author": who(&parts.author),
        "committer": who(&parts.committer),
    });
    let (s, v) = send(c, "POST", format!("/repos/{repo}/git/commits"), body)?;
    if s != 201 {
        bail!(
            "GitHub did not make the commit {want} (POST git/commits -> {s}: {})",
            v["message"].as_str().unwrap_or("")
        );
    }
    let got = sha_of(&v, "/sha").unwrap_or_default();
    if got != want {
        bail!("GitHub made {got} from the parts of {want}, not {want}: some byte differs, so the branch is not moved");
    }
    match v.pointer("/verification/reason").and_then(Value::as_str) {
        Some("unsigned") => Ok(()),
        r => bail!("GitHub calls the commit {want} {r:?}, not unsigned: the branch is not moved"),
    }
}

/// Create `name` at `sha`, deleting nothing: done when it is made, or when it already names `sha`.
pub fn keep_ref(c: &Client, repo: &str, name: &str, sha: &str) -> Result<()> {
    ref_name(repo, name)?;
    let (s, v) = send(c, "POST", format!("/repos/{repo}/git/refs"), json!({ "ref": name, "sha": sha }))?;
    if s == 201 {
        return Ok(());
    }
    match ref_commit(c, repo, name)? {
        Some(have) if have == sha => Ok(()),
        Some(have) => bail!("{name} already names {have}, not {sha}: nothing was moved"),
        None => bail!(
            "GitHub did not create {name} (POST git/refs -> {s}: {})",
            v["message"].as_str().unwrap_or("")
        ),
    }
}

/// Move `name` from `before` to `after` in one compare-and-swap (GraphQL `updateRefs`, forced so
/// `after` need not contain `before`); GitHub refuses when the ref is not `before`.
pub fn swap_ref(c: &Client, repo_id: &str, name: &str, before: &str, after: &str) -> Result<()> {
    ref_name(repo_id, name)?;
    let query = "mutation($repositoryId: ID!, $refUpdates: [RefUpdate!]!) { updateRefs(input: {repositoryId: $repositoryId, refUpdates: $refUpdates}) { clientMutationId } }";
    let body = json!({
        "query": query,
        "operationName": null,
        "variables": {
            "repositoryId": repo_id,
            "refUpdates": [{ "name": name, "beforeOid": before, "afterOid": after, "force": true }],
        },
    });
    let (s, v) = send(c, "POST", "/graphql".into(), body)?;
    if s != 200 {
        bail!("updateRefs -> {s}");
    }
    if let Some(e) = v["errors"].as_array().filter(|e| !e.is_empty()) {
        bail!(
            "GitHub refused to move {name} from {before} to {after}: {}",
            e.iter().filter_map(|x| x["message"].as_str()).collect::<Vec<_>>().join("; ")
        );
    }
    if v.pointer("/data/updateRefs").is_none_or(Value::is_null) {
        bail!("updateRefs answered without data: {name} may not have moved");
    }
    Ok(())
}

/// What [`push_commit`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pushed {
    /// the ref the old tip is kept on
    pub kept: String,
}

/// Push the commit `tip` (its `parts` read from a local object store) to `branch` of `repo`,
/// leased on `lease`, over the API alone. In order, sending nothing until every check holds:
/// `branch` is `wip/*`; `repo` is itself (not renamed) and `branch` is not its default branch;
/// origin's `branch` is `lease`; `tip` is one unsigned commit whose one parent is the default
/// branch's head now and whose tree is `lease`'s tree. Then: the lease is kept on
/// `refs/cake/pins/<lease>`, the commit is made (and must come back as `tip`, unsigned), the
/// branch moves by compare-and-swap, and it is read back.
pub fn push_commit(
    c: &Client,
    repo: &str,
    branch: &str,
    lease: &str,
    tip: &str,
    parts: &CommitParts,
) -> Result<Pushed> {
    if !branch.starts_with("wip/") || branch.contains("..") || branch.ends_with('/') {
        bail!("{branch} is not a wip branch (wip/*): only a wip is pushed this way");
    }
    // the parts must make the tip before GitHub is asked anything: a misread object stops here
    let id = commit_id(parts)?;
    if !parts.signed && id != tip {
        bail!("the parts read for {tip} make {id}: the commit cannot be made again from them; nothing was sent");
    }
    let (repo_id, default) = repository(c, repo)?;
    if branch == default {
        bail!("{branch} is {repo}'s default branch: never pushed");
    }
    let name = format!("refs/heads/{branch}");
    match ref_commit(c, repo, &name)? {
        Some(h) if h == lease => {}
        Some(h) => bail!("origin's {branch} is {h}, not the lease {lease}: nothing was sent"),
        None => bail!("origin has no {branch}: the first push of a wip is its owner's own"),
    }
    let main = ref_commit(c, repo, &format!("refs/heads/{default}"))?
        .ok_or_else(|| anyhow!("{repo} has no {default}"))?;
    if parts.parents != [main.clone()] {
        bail!(
            "the tip {tip} is not one commit on {default} ({main}): its parents are [{}]; nothing was sent",
            parts.parents.join(", ")
        );
    }
    if parts.signed {
        bail!("the tip {tip} is signed (a gpgsig header): the one wip commit is unsigned; nothing was sent");
    }
    let (lease_tree, _) = commit_tree(c, repo, lease)?;
    if parts.tree != lease_tree {
        bail!(
            "the tip {tip}'s tree {} is not the lease {lease}'s tree {lease_tree}: a stand-push only flattens, it changes no file; nothing was sent",
            parts.tree
        );
    }
    let kept = format!("refs/cake/pins/{lease}");
    keep_ref(c, repo, &kept, lease)?;
    create_commit(c, repo, tip, parts)?;
    swap_ref(c, &repo_id, &name, lease, tip)?;
    match ref_commit(c, repo, &name)? {
        Some(h) if h == tip => Ok(Pushed { kept }),
        h => bail!("{branch} reads {h:?} after the swap, not {tip}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_object_parses_with_its_dates_at_their_own_offset() {
        let raw = "tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\nparent 1111111111111111111111111111111111111111\nauthor A B <a@b> 1765792800 +0100\ncommitter C <c@d> 1765792800 -0530\n\nwip: one\n\nbody\n";
        let p = parse_commit(raw).unwrap();
        assert_eq!(p.tree, "4b825dc642cb6eb9a060e54bf8d69288fbee4904");
        assert_eq!(p.parents, ["1111111111111111111111111111111111111111"]);
        assert_eq!(p.author.name, "A B");
        assert_eq!(p.author.date, "2025-12-15T11:00:00+01:00");
        assert_eq!(p.committer.date, "2025-12-15T04:30:00-05:30");
        assert_eq!(p.message, "wip: one\n\nbody\n");
        assert!(!p.signed && p.other_headers.is_empty());
    }

    #[test]
    fn a_signature_or_another_header_is_seen() {
        let raw = "tree t\nauthor A <a> 0 +0000\ncommitter A <a> 0 +0000\ngpgsig -----BEGIN PGP SIGNATURE-----\n abc\n -----END PGP SIGNATURE-----\n\nm\n";
        let p = parse_commit(raw).unwrap();
        assert!(p.signed && p.other_headers.is_empty(), "{p:?}");
        assert_eq!(p.author.date, "1970-01-01T00:00:00+00:00");
        let p = parse_commit("tree t\nauthor A <a> 0 +0000\ncommitter A <a> 0 +0000\nencoding latin1\n\nm\n").unwrap();
        assert_eq!(p.other_headers, ["encoding"]);
    }

    #[test]
    fn the_commit_id_is_gits() {
        // `printf 'tree 4b82…\nauthor A <a> 0 +0000\ncommitter A <a> 0 +0000\n\nm\n' | git hash-object -t commit --stdin`
        let p = parse_commit("tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\nauthor A <a> 0 +0000\ncommitter A <a> 0 +0000\n\nm\n").unwrap();
        assert_eq!(commit_id(&p).unwrap(), "539a417d55a7caaabb046ebe24193ef834d26576");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(git_date("2025-12-15T04:30:00-05:30").unwrap(), "1765792800 -0530");
        assert_eq!(git_date("2025-12-15T10:00:00Z").unwrap(), "1765792800 +0000");
    }

    #[test]
    fn civil_dates_hold_across_leap_years() {
        assert_eq!(iso(951_782_400, "+0000").unwrap(), "2000-02-29T00:00:00+00:00");
        assert_eq!(iso(0, "-0100").unwrap(), "1969-12-31T23:00:00-01:00");
        assert!(iso(0, "0100").is_none() && iso(0, "+01").is_none());
    }

    /// A loopback HTTP server that answers one connection per item of `answers`, in order, with
    /// that status and JSON body. Returns its base and the thread to join.
    fn serve(answers: Vec<(u16, String)>) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            for (status, body) in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
            }
        });
        (base, thread)
    }

    const ID: &str = "f284969b013f7ddc5d742613bcc0afa515112f49";

    /// `branch_commit` of `b`, against a server that gives `answers`.
    fn asked(answers: &[(u16, serde_json::Value)]) -> Result<Option<String>> {
        let (base, thread) = serve(answers.iter().map(|(s, v)| (*s, v.to_string())).collect());
        let got = branch_commit(&Client::ambient(&base).require_fresh(), "o/r", "b");
        thread.join().unwrap();
        got
    }

    #[test]
    fn a_branch_name_is_one_git_would_take() {
        for ok in ["main", "topic/child", "a.b", "v1.2-x_y", "a+b", "é"] {
            assert!(is_branch_name(ok), "{ok}");
        }
        for bad in [
            "", "@", "HEAD", "-x", "/x", "x/", "x.", "a..b", "a//b", "a@{b", "a b", "a\tb", "a~b",
            "a^b", "a:b", "a?b", "a*b", "a[b", "a\\b", ".a", "a/.b", "a.lock", "a.lock/b", "a\u{7f}b",
        ] {
            assert!(!is_branch_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_branch_that_is_there_is_that_ref_a_commit_and_a_full_id() {
        let entry = |name: &str, sha: &str, kind: &str| json!({ "ref": name, "object": { "sha": sha, "type": kind } });
        assert_eq!(
            asked(&[(200, entry("refs/heads/b", ID, "commit"))]).unwrap().as_deref(),
            Some(ID)
        );
        for wrong in [
            // another ref, a short id, a name where an id goes, a tag object, no object at all
            entry("refs/heads/b2", ID, "commit"),
            entry("refs/heads/b", &ID[..12], "commit"),
            entry("refs/heads/b", "main", "commit"),
            entry("refs/heads/b", ID, "tag"),
            json!({ "ref": "refs/heads/b" }),
            json!([]),
        ] {
            let e = asked(&[(200, wrong.clone())]).unwrap_err().to_string();
            assert!(e.contains("did not answer with that ref at a full object id"), "{wrong}: {e}");
        }
        // a status that is neither 200 nor 404 is no answer
        assert!(asked(&[(301, json!({}))]).is_err());
        assert!(asked(&[(500, json!({}))]).is_err());
    }

    #[test]
    fn a_branch_is_absent_only_when_the_matching_list_can_be_read() {
        let entry = |name: &str, sha: &str| json!({ "ref": name, "object": { "sha": sha, "type": "commit" } });
        let gone = (404, json!({ "message": "Not Found" }));
        assert_eq!(asked(&[gone.clone(), (200, json!([]))]).unwrap(), None);
        assert_eq!(
            asked(&[gone.clone(), (200, json!([entry("refs/heads/b2", ID), entry("refs/heads/b/x", ID)]))]).unwrap(),
            None
        );
        for unread in [
            // the branch itself, an entry with no name, a name that is not text, another prefix,
            // a short id
            json!([entry("refs/heads/b", ID)]),
            json!([{ "object": { "sha": ID, "type": "commit" } }]),
            json!([{ "ref": 7, "object": { "sha": ID, "type": "commit" } }]),
            json!([entry("refs/tags/b", ID)]),
            json!([entry("refs/heads/b2", "abc")]),
            json!(["refs/heads/b2"]),
        ] {
            let e = asked(&[gone.clone(), (200, unread.clone())]).unwrap_err().to_string();
            assert!(e.contains("could not confirm"), "{unread}: {e}");
        }
        let e = asked(&[gone.clone(), (200, json!({}))]).unwrap_err().to_string();
        assert!(e.contains("could not confirm"), "{e}");
        assert!(asked(&[gone.clone(), (404, json!({}))]).is_err());
        assert!(asked(&[gone, (500, json!({}))]).is_err());
    }

    #[test]
    fn a_name_that_is_no_branch_is_never_asked() {
        // nothing listens here: a request would be a connection error, not this message
        let c = Client::ambient("http://127.0.0.1:1");
        for bad in ["a?state=all", "refs/heads/../x", "a b", "-x", ""] {
            let e = branch_commit(&c, "o/r", bad).unwrap_err().to_string();
            assert!(e.contains("is not a branch name"), "{bad}: {e}");
        }
    }

    /// `ref_commit` itself holds the name to a ref git would take, so every caller (a branch
    /// read, the wip's lease, the kept pin, the read back after a swap) is checked, not only
    /// `branch_commit`.
    #[test]
    fn a_ref_that_is_no_ref_name_is_never_asked() {
        // nothing listens here: a request would be a connection error, not this message
        let c = Client::ambient("http://127.0.0.1:1");
        for bad in [
            "refs/heads/a?state=all",
            "refs/heads/../x",
            "refs/heads/a b",
            "refs/heads/-x",
            "refs/heads/",
            "refs/heads/a/",
            "refs/cake/pins/a..b",
            "refs/tags/v1?x",
            "refs/",
            // a ref nested in a branch reads as one ref and is written as another
            "refs/heads/refs/heads/x",
            "refs/heads/refs/tags/x",
        ] {
            let e = ref_commit(&c, "o/r", bad).unwrap_err().to_string();
            assert!(e.contains("is not a ref name git would take"), "{bad}: {e}");
            // the two writes are held to the same name before anything is sent
            let e = keep_ref(&c, "o/r", bad, ID).unwrap_err().to_string();
            assert!(e.contains("is not a ref name git would take"), "{bad}: {e}");
            let e = swap_ref(&c, "R_1", bad, ID, ID).unwrap_err().to_string();
            assert!(e.contains("is not a ref name git would take"), "{bad}: {e}");
        }
        let e = ref_commit(&c, "o/r", "heads/b").unwrap_err().to_string();
        assert!(e.contains("is not a full ref name"), "{e}");
    }

    /// [`serve`] for one answer, which the server marks as a hub's stale fallback.
    fn serve_stale(body: String) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            let head = format!(
                "HTTP/1.1 200 X\r\nX-Cake-Stale: 1\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
        });
        (base, thread)
    }

    /// The reads a push stands on (a ref, a commit's tree, the repository) refuse a hub's stale
    /// answer though the client was not made fresh: each answer here would otherwise be taken.
    #[test]
    fn a_ref_a_commit_and_the_repository_refuse_a_stale_answer_from_any_client() {
        let a_ref = json!({ "ref": "refs/heads/b", "object": { "sha": ID, "type": "commit" } });
        let (base, thread) = serve_stale(a_ref.to_string());
        let e = ref_commit(&Client::ambient(&base), "o/r", "refs/heads/b").unwrap_err().to_string();
        thread.join().unwrap();
        assert!(e.contains("stale answer"), "{e}");

        let a_commit = json!({ "sha": ID, "tree": { "sha": ID }, "parents": [] });
        let (base, thread) = serve_stale(a_commit.to_string());
        let e = commit_tree(&Client::ambient(&base), "o/r", ID).unwrap_err().to_string();
        thread.join().unwrap();
        assert!(e.contains("stale answer"), "{e}");

        let a_repo = json!({ "full_name": "o/r", "node_id": "R_1", "default_branch": "main" });
        let (base, thread) = serve_stale(a_repo.to_string());
        let e = repository(&Client::ambient(&base), "o/r").unwrap_err().to_string();
        thread.join().unwrap();
        assert!(e.contains("stale answer"), "{e}");
    }
}
