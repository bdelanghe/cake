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

fn sha_of(v: &Value, at: &str) -> Option<String> {
    v.pointer(at).and_then(Value::as_str).map(str::to_string)
}

/// The commit a ref names now (`refs/heads/x` or any `refs/…`), `None` when there is no such ref.
pub fn ref_commit(c: &Client, repo: &str, name: &str) -> Result<Option<String>> {
    let short = name
        .strip_prefix("refs/")
        .ok_or_else(|| anyhow!("{name} is not a full ref name"))?;
    let encoded = short
        .split('/')
        .map(crate::read::enc)
        .collect::<Vec<_>>()
        .join("/");
    let get = |endpoint| {
        c.send_to(
            &Request {
                method: "GET".into(),
                path: format!("/repos/{repo}/git/{endpoint}/{encoded}"),
                body: Value::Null,
                slice: None,
            },
            true,
        )
    };
    let (s, v) = get("ref")?;
    match s {
        // GitHub also answers 404 for repositories the caller cannot read. A matching-refs
        // query uses the same Contents permission and answers 200 even with zero matches.
        404 => match get("matching-refs")? {
            (200, Value::Array(refs))
                if refs
                    .iter()
                    .all(|r| r["ref"].as_str().is_some_and(|r| r != name)) =>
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
        200 => match (v["ref"].as_str(), sha_of(&v, "/object/sha")) {
            // `git/ref` names the ref exactly (`git/refs` would match a prefix)
            (Some(r), Some(sha)) if r == name => Ok(Some(sha)),
            _ => bail!("GET git/ref/{short} on {repo} did not answer with that ref"),
        },
        _ => bail!("GET git/ref/{short} on {repo} -> {s}"),
    }
}

/// A full sha1 commit id as GitHub writes it: 40 lowercase hex digits. The objects store is keyed
/// by this one form, so a commit has one file and no short or upper-case id names another.
fn is_full_id(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn full_id(sha: &str) -> Result<()> {
    if !is_full_id(sha) {
        bail!("{sha:?} is not a full commit id (40 lowercase hex digits): nothing is looked up or read");
    }
    Ok(())
}

/// `(tree, parents)`, only when each is a full id.
fn whole(sha: &str, tree: String, parents: Vec<String>) -> Result<(String, Vec<String>)> {
    if !is_full_id(&tree) {
        bail!("commit {sha}'s tree {tree:?} is not a full id");
    }
    if let Some(p) = parents.iter().find(|p| !is_full_id(p)) {
        bail!("commit {sha}'s parent {p:?} is not a full id");
    }
    Ok((tree, parents))
}

/// A commit's tree and parents, as GitHub has it. A commit never changes, so the answer is kept
/// in the objects store (kind `commit`, keyed by the full commit id, and naming that id inside)
/// and GitHub is asked once per commit, not once per run. Not for a push guard: a guard asks
/// GitHub itself ([`read_commit_tree`]), since a file on disk is not GitHub's word.
pub fn commit_tree(c: &Client, repo: &str, sha: &str) -> Result<(String, Vec<String>)> {
    commit_tree_with(sha, || read_commit_tree(c, repo, sha))
}

/// `commit_tree` over any reader, so a test can count the reads. With no ambient store the
/// reader is asked each time, under the same checks.
pub fn commit_tree_with<F>(sha: &str, read: F) -> Result<(String, Vec<String>)>
where
    F: FnOnce() -> Result<(String, Vec<String>)>,
{
    match cake_core::objects::Store::ambient() {
        Some(store) => commit_tree_in(&store, sha, read),
        None => {
            full_id(sha)?;
            let (tree, parents) = read()?;
            whole(sha, tree, parents)
        }
    }
}

/// `commit_tree_with` over a given store, not the ambient one. `sha` must be a full id before
/// anything is looked up. A stored answer is taken only when it names `sha` itself; one that
/// names another commit, or is not in this shape, is refused and never read around.
pub fn commit_tree_in<F>(
    store: &cake_core::objects::Store,
    sha: &str,
    read: F,
) -> Result<(String, Vec<String>)>
where
    F: FnOnce() -> Result<(String, Vec<String>)>,
{
    full_id(sha)?;
    if let Some(kept) = store.get::<Value>("commit", sha) {
        return kept_commit(sha, &kept)
            .map_err(|e| anyhow!("the objects store's commit {sha} is refused: {e}; nothing is taken from it"));
    }
    let (tree, parents) = read()?;
    let (tree, parents) = whole(sha, tree, parents)?;
    let _ = store.put("commit", sha, &json!({ "sha": sha, "tree": tree, "parents": parents }));
    Ok((tree, parents))
}

/// A stored commit answer, held to the id it is filed under.
fn kept_commit(sha: &str, kept: &Value) -> Result<(String, Vec<String>)> {
    match kept["sha"].as_str() {
        Some(named) if named == sha => {}
        named => bail!("it is filed under {sha} and names {named:?}"),
    }
    let tree = sha_of(kept, "/tree").ok_or_else(|| anyhow!("it has no tree"))?;
    let parents = kept["parents"]
        .as_array()
        .ok_or_else(|| anyhow!("it has no parents list"))?
        .iter()
        .map(|p| p.as_str().map(str::to_string).ok_or_else(|| anyhow!("a parent is not a string")))
        .collect::<Result<Vec<_>>>()?;
    whole(sha, tree, parents)
}

/// A commit's tree and parents, asked of GitHub now: never the objects store, and never a stale
/// hub answer ([`Client::send_fresh`]). The answer must name the commit asked for.
fn read_commit_tree(c: &Client, repo: &str, sha: &str) -> Result<(String, Vec<String>)> {
    full_id(sha)?;
    let (s, v) = c.send_fresh(&Request {
        method: "GET".into(),
        path: format!("/repos/{repo}/git/commits/{sha}"),
        body: Value::Null,
        slice: None,
    })?;
    if s != 200 {
        bail!("GitHub has no commit {sha} in {repo} (GET git/commits -> {s})");
    }
    match v["sha"].as_str() {
        Some(named) if named == sha => {}
        named => bail!("GitHub answered for commit {sha} with {named:?}"),
    }
    let tree = sha_of(&v, "/tree/sha").ok_or_else(|| anyhow!("commit {sha} has no tree in GitHub's answer"))?;
    let parents = v["parents"]
        .as_array()
        .ok_or_else(|| anyhow!("commit {sha} has no parents list in GitHub's answer"))?
        .iter()
        .map(|p| sha_of(p, "/sha").ok_or_else(|| anyhow!("commit {sha} has a parent with no sha in GitHub's answer")))
        .collect::<Result<Vec<_>>>()?;
    whole(sha, tree, parents)
}

/// The repository's GraphQL node id and default branch (`GET /repos/{repo}`).
pub fn repository(c: &Client, repo: &str) -> Result<(String, String)> {
    let (s, v) = send(c, "GET", format!("/repos/{repo}"), Value::Null)?;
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
    // the guard's tree is GitHub's own answer now, not a file in the objects store
    let (lease_tree, _) = read_commit_tree(c, repo, lease)?;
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
    use std::cell::Cell;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const T: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
    const P: &str = "1111111111111111111111111111111111111111";

    #[test]
    fn a_commit_is_asked_of_github_once_per_sha() {
        let dir = tempfile::tempdir().unwrap();
        let store = cake_core::objects::Store::at(dir.path());
        let calls = Cell::new(0);
        let read = || {
            calls.set(calls.get() + 1);
            Ok((T.to_string(), vec![P.to_string()]))
        };
        let a = commit_tree_in(&store, A, read).unwrap();
        let b = commit_tree_in(&store, A, read).unwrap();
        assert_eq!(a, b);
        assert_eq!(a, (T.to_string(), vec![P.to_string()]));
        assert_eq!(calls.get(), 1, "the second ask is a hit");
        commit_tree_in(&store, B, read).unwrap();
        assert_eq!(calls.get(), 2, "another sha is another read");
        let kept: Value = store.get("commit", A).unwrap();
        assert_eq!(kept["sha"], A, "the stored answer names its commit");
    }

    #[test]
    fn a_commit_is_asked_by_its_full_id_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = cake_core::objects::Store::at(dir.path());
        let calls = Cell::new(0);
        let read = || {
            calls.set(calls.get() + 1);
            Ok((T.to_string(), vec![]))
        };
        let upper = A.to_uppercase();
        let long = format!("{A}{}", &A[..24]);
        for id in ["abc123", "", &A[..39], upper.as_str(), long.as_str(), "refs/heads/main", "../aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"] {
            let e = commit_tree_in(&store, id, read).unwrap_err().to_string();
            assert!(e.contains("not a full commit id"), "{id}: {e}");
        }
        assert_eq!(calls.get(), 0, "nothing was read");
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none(), "nothing was stored");
    }

    #[test]
    fn a_commit_is_asked_and_a_stored_answer_for_another_commit_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let store = cake_core::objects::Store::at(dir.path());
        let calls = Cell::new(0);
        let read = || {
            calls.set(calls.get() + 1);
            Ok((T.to_string(), vec![]))
        };
        // B's answer filed under A, an answer that names no commit (the older tuple shape),
        // and one whose tree is not a full id
        for kept in [
            json!({ "sha": B, "tree": T, "parents": [] }),
            json!([T, []]),
            json!({ "tree": T, "parents": [] }),
            json!({ "sha": A, "tree": "tree1", "parents": [] }),
            json!({ "sha": A, "tree": T, "parents": ["p1"] }),
            json!({ "sha": A, "tree": T }),
        ] {
            store.put("commit", A, &kept).unwrap();
            let e = commit_tree_in(&store, A, read).unwrap_err().to_string();
            assert!(e.contains("is refused") && e.contains("nothing is taken from it"), "{kept}: {e}");
        }
        assert_eq!(calls.get(), 0, "a refused file is not read around");
    }

    #[test]
    fn a_commit_is_asked_and_an_answer_with_a_short_id_is_not_stored() {
        let dir = tempfile::tempdir().unwrap();
        let store = cake_core::objects::Store::at(dir.path());
        for (tree, parents) in [("tree1", vec![]), (T, vec!["p1".to_string()])] {
            let e = commit_tree_in(&store, A, || Ok((tree.to_string(), parents.clone()))).unwrap_err().to_string();
            assert!(e.contains("is not a full id"), "{e}");
            assert!(store.get::<Value>("commit", A).is_none(), "nothing was stored");
        }
    }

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
}
