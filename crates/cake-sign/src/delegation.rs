//! A standing delegation: Bobby's Touch ID signature, once, letting named chitin seats order
//! routine `cake serve` work in named repositories for at most 30 days, so each such order does
//! not need his signature of its own (docs/signing.md, "Standing delegation").
//!
//! It is the passkey [`Grant`]'s pattern for another purpose: one line Bobby reads whole in the
//! Touch ID prompt, signed by the one root ([`BOBBY_SPKI`]) over chitin's canonical `say` lines to
//! its own recipient ([`DELEGATION_RECIPIENT`]), so a landing, a grant and a delegation never
//! verify as one another. No new key. Only Touch ID signs one: like a grant, a delegation is
//! standing authority, and a passkey cannot grant.
//!
//! What it may name is a fixed list of [`Act`]s. Merging, closing, deleting, asking anyone for
//! review, assigning anyone and pushing a wip have no delegable word: they are never delegated.
//! A delegation covers only `cake serve` orders, and only for repositories in the targets file
//! (declared in home, the owner's wips).
//!
//! The file is the user's and anyone can write it; it counts only by its signature. Revoking
//! narrows, so it needs no signature: an id on the revoked list, or a [`DELEGATION_NOT_BEFORE`]
//! raised in a cake release (which ends every delegation issued before it, whatever is on disk).

use super::*;

/// The recipient line of the Touch ID input for a delegation.
pub const DELEGATION_RECIPIENT: &str = "cake-serve-delegation";
/// A delegation issued before this moment (unix seconds; 2026-12-12 00:00:00 UTC) counts for
/// nothing. Raising it and releasing cake revokes every delegation issued before the new value.
pub const DELEGATION_NOT_BEFORE: u64 = 1_797_033_600;
/// A delegation lasts at most this long from its issue: 30 days.
pub const DELEGATION_MAX_LIFE: u64 = 30 * 24 * 60 * 60;
/// The Touch ID prompt shows a message whole up to this many characters ([`GRANT_TEXT_MAX`]).
pub const DELEGATION_TEXT_MAX: usize = GRANT_TEXT_MAX;
/// What the text says is never delegated, in every delegation.
pub const NEVER: &str = "Never merge, close, delete, push a wip or ask or assign anyone.";

/// The floor a delegation's issue time is held to. Always [`DELEGATION_NOT_BEFORE`] in a
/// packaged build; a `test-signers` build takes `CAKE_TEST_DELEGATION_NOT_BEFORE` when set.
pub fn delegation_not_before() -> u64 {
    #[cfg(feature = "test-signers")]
    if let Some(t) = std::env::var("CAKE_TEST_DELEGATION_NOT_BEFORE").ok().and_then(|v| v.parse().ok()) {
        return t;
    }
    DELEGATION_NOT_BEFORE
}

/// One kind of thing a `cake serve` order does. Every request a serve order sends, and every push,
/// is exactly one of these (signed.rs sorts them with the matcher that writes the `#` lines).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Act {
    /// push a slice branch (`pr/*`, `stack/*`, `cake/*`), new or replaced
    PushSlices,
    /// open a pull request
    OpenPrs,
    /// change a pull request's title, body or base
    EditPrs,
    /// mark a pull request ready for review
    MarkReady,
    /// set a pull request's labels, or remove them
    Labels,
    /// take a stack apart, make one or add to one
    Stacks,
    /// ask someone for review, or remove a request: notifies a person, never delegable
    Reviewers,
    /// assign or unassign someone: notifies a person, never delegable
    Assignees,
    /// force-push the wip branch: `bobby`'s own order only, never delegable
    PushWip,
}

impl Act {
    /// The acts a delegation may name, in the order its text lists them.
    pub const DELEGABLE: [Act; 6] = [
        Act::PushSlices,
        Act::OpenPrs,
        Act::EditPrs,
        Act::MarkReady,
        Act::Labels,
        Act::Stacks,
    ];

    pub fn delegable(self) -> bool {
        Self::DELEGABLE.contains(&self)
    }

    /// The word on the command line and in the file.
    pub fn name(self) -> &'static str {
        match self {
            Act::PushSlices => "push-slices",
            Act::OpenPrs => "open-prs",
            Act::EditPrs => "edit-prs",
            Act::MarkReady => "mark-ready",
            Act::Labels => "labels",
            Act::Stacks => "stacks",
            Act::Reviewers => "reviewers",
            Act::Assignees => "assignees",
            Act::PushWip => "push-wip",
        }
    }

    /// What the text says for it.
    pub fn words(self) -> &'static str {
        match self {
            Act::PushSlices => "push slice branches",
            Act::OpenPrs => "open PRs",
            Act::EditPrs => "edit PRs",
            Act::MarkReady => "mark PRs ready",
            Act::Labels => "set labels",
            Act::Stacks => "change stacks",
            Act::Reviewers => "ask or unask reviewers",
            Act::Assignees => "assign people",
            Act::PushWip => "push a wip",
        }
    }

    pub fn parse(s: &str) -> Option<Act> {
        [
            Act::PushSlices,
            Act::OpenPrs,
            Act::EditPrs,
            Act::MarkReady,
            Act::Labels,
            Act::Stacks,
            Act::Reviewers,
            Act::Assignees,
            Act::PushWip,
        ]
        .into_iter()
        .find(|a| a.name() == s)
    }
}

/// Bobby's Touch ID signature letting the seats in `from` order the `acts` in `repos`, from
/// `issued` until `expires`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Delegation {
    /// unix seconds
    pub issued: u64,
    pub expires: u64,
    /// the chitin seats whose orders it covers
    pub from: Vec<String>,
    /// owners (`empathic`) or repositories (`empathic/clax`)
    pub repos: Vec<String>,
    pub acts: Vec<Act>,
    #[serde(default)]
    pub nonce: String,
    #[serde(default)]
    pub sig: String,
}

fn seat_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 40
        && s.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && s != BOBBY
}

fn repo_ok(s: &str) -> bool {
    let word = |w: &str| {
        !w.is_empty()
            && w.len() <= 100
            && w != "."
            && w != ".."
            && w.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    };
    match s.split_once('/') {
        Some((o, r)) => word(o) && word(r),
        None => word(s),
    }
}

fn each_once(l: &[String]) -> bool {
    l.iter().all(|x| l.iter().filter(|y| y.eq_ignore_ascii_case(x)).count() == 1)
}

impl Delegation {
    /// The one line Touch ID shows and signs: who may order, what, where, what never, from when
    /// until when in UTC.
    pub fn text(&self) -> String {
        let acts: Vec<&str> = self.acts.iter().map(|a| a.words()).collect();
        format!(
            "cake: serve orders from {} may {} in {}. {NEVER} From now, {}, to {} UTC.",
            self.from.join(", "),
            acts.join(", "),
            self.repos.join(", "),
            stamp(self.issued),
            stamp(self.expires)
        )
    }

    /// Its name in receipts, replies and the revoked list: 16 hex digits over the text and nonce.
    pub fn id(&self) -> String {
        hex(&sha256(format!("{}\n{}", self.text(), self.nonce).as_bytes()))[..16].to_string()
    }

    /// Well formed, as cake would propose it: 1 to 8 seats and repositories, each once; 1 to 6
    /// acts, each delegable, each once, in the listed order; no longer than
    /// [`DELEGATION_MAX_LIFE`]; a text the prompt shows whole.
    fn shape(&self) -> Result<()> {
        ensure!(
            (1..=8).contains(&self.from.len()) && self.from.iter().all(|s| seat_ok(s)) && each_once(&self.from),
            "a delegation names 1 to 8 seats, each once, never {BOBBY} (lowercase letters, digits and -)"
        );
        ensure!(
            (1..=8).contains(&self.repos.len()) && self.repos.iter().all(|r| repo_ok(r)) && each_once(&self.repos),
            "a delegation names 1 to 8 owners or owner/repo names, each once"
        );
        ensure!(
            !self.acts.is_empty(),
            "a delegation names at least one act"
        );
        if let Some(a) = self.acts.iter().find(|a| !a.delegable()) {
            bail!("{} ({}) is never delegated", a.name(), a.words());
        }
        let mut sorted = self.acts.clone();
        sorted.sort();
        sorted.dedup();
        ensure!(sorted == self.acts, "a delegation names each act once, in the listed order");
        ensure!(
            self.expires > self.issued && self.expires - self.issued <= DELEGATION_MAX_LIFE,
            "a delegation lasts at most {} days",
            DELEGATION_MAX_LIFE / 86_400
        );
        let n = self.text().chars().count();
        ensure!(
            n <= DELEGATION_TEXT_MAX,
            "the delegation's text is {n} characters and the Touch ID prompt shows at most {DELEGATION_TEXT_MAX} whole: name fewer seats, repositories or acts"
        );
        Ok(())
    }

    /// Bobby signed exactly this delegation, and it is well formed. Says nothing about whether
    /// it counts now ([`verify`](Delegation::verify)).
    pub fn signed(&self, root: &str) -> Result<()> {
        self.shape()?;
        ensure!(
            self.nonce.len() >= 16 && self.nonce.bytes().all(|c| c.is_ascii_hexdigit()),
            "the delegation is not signed"
        );
        let (bytes, _) = se_input_to(DELEGATION_RECIPIENT, &self.text(), &self.nonce);
        verify_spki(root, bytes.as_bytes(), &self.sig)
            .context("the delegation is not signed by Bobby's key")
    }

    /// It counts at `now`: issued no later than now (a minute for clocks) and not before
    /// `not_before`, not expired, not on the `revoked` list, and [`signed`](Delegation::signed).
    pub fn verify(&self, root: &str, now: u64, not_before: u64, revoked: &[String]) -> Result<()> {
        ensure!(self.issued <= now + 60, "the delegation is dated in the future");
        ensure!(
            self.issued >= not_before,
            "the delegation (issued {} UTC) is revoked: this cake counts only delegations issued from {} UTC on",
            stamp(self.issued),
            stamp(not_before)
        );
        ensure!(now < self.expires, "the delegation expired at {} UTC", stamp(self.expires));
        self.signed(root)?;
        let id = self.id();
        ensure!(!revoked.iter().any(|r| *r == id), "the delegation {id} is revoked");
        Ok(())
    }

    /// It names `from` and covers `repo` (an owner names every repository of it; names are
    /// GitHub's, case ignored).
    pub fn covers(&self, from: &str, repo: &str) -> Result<()> {
        ensure!(
            self.from.iter().any(|s| s == from),
            "the delegation does not name {from}"
        );
        let owner = repo.split_once('/').map_or(repo, |(o, _)| o);
        ensure!(
            self.repos.iter().any(|r| if r.contains('/') {
                r.eq_ignore_ascii_case(repo)
            } else {
                r.eq_ignore_ascii_case(owner)
            }),
            "the delegation does not cover {repo}"
        );
        Ok(())
    }

    /// Every act in `acts` is one it names; else the first that is not.
    pub fn allows(&self, acts: &[Act]) -> Result<()> {
        if let Some(a) = acts.iter().find(|a| !self.acts.contains(a)) {
            if a.delegable() {
                bail!("the order would {} and the delegation does not say it may", a.words());
            }
            bail!("the order would {}, which is never delegated", a.words());
        }
        Ok(())
    }
}

/// A delegation for `from`, `repos` and `acts`, ready for Touch ID: from `now` for `days` days.
pub fn propose(from: &[String], repos: &[String], acts: &[Act], now: u64, days: u64) -> Result<Delegation> {
    ensure!(
        (1..=DELEGATION_MAX_LIFE / 86_400).contains(&days),
        "a delegation lasts 1 to {} days, not {days}",
        DELEGATION_MAX_LIFE / 86_400
    );
    let mut acts = acts.to_vec();
    acts.sort();
    acts.dedup();
    let d = Delegation {
        issued: now,
        expires: now + days * 86_400,
        from: from.to_vec(),
        repos: repos.to_vec(),
        acts,
        nonce: String::new(),
        sig: String::new(),
    };
    d.shape().context("nothing was asked")?;
    Ok(d)
}

/// Ask Touch ID to sign `d` (one prompt) and check the answer.
pub fn sign(spawn: SignerCommand, signer: &str, root: &str, mut d: Delegation) -> Result<Delegation> {
    match se_sign(spawn, signer, DELEGATION_RECIPIENT, &d.text())? {
        Se::Signed { nonce, sig } => {
            d.nonce = nonce;
            d.sig = sig;
            d.verify(root, now(), delegation_not_before(), &[])
                .context("the Touch ID signer answered, but not with a delegation that counts")?;
            Ok(d)
        }
        Se::Cancelled(e) => bail!("not delegated: Touch ID was not completed ({e}); nothing changed"),
        Se::Unavailable(e) => bail!("not delegated: Touch ID is not available ({e}); nothing changed"),
    }
}

/// Where signed-serve keeps the delegation, the revoked ids and its receipts, in its state dir.
pub fn file(state: &Path) -> PathBuf {
    state.join("delegation.json")
}

pub fn revoked_file(state: &Path) -> PathBuf {
    state.join("delegation-revoked")
}

pub fn receipts_file(state: &Path) -> PathBuf {
    state.join("delegated.jsonl")
}

pub fn read(path: &Path) -> Option<Delegation> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

pub fn write(path: &Path, d: &Delegation) -> Result<()> {
    write_atomic(path, d)
}

/// The revoked ids: one per line; anything else on a line is ignored.
pub fn revoked(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| valid_id(l))
        .map(String::from)
        .collect()
}

/// Add `id` to the revoked list (appended and synced). Narrowing: no signature.
pub fn revoke(path: &Path, id: &str) -> Result<()> {
    ensure!(valid_id(id), "a delegation id is 16 hex digits");
    if revoked(path).iter().any(|r| r == id) {
        return Ok(());
    }
    std::fs::create_dir_all(path.parent().expect("a file path"))?;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(format!("{id}\n").as_bytes())?;
    f.sync_all()?;
    Ok(())
}

/// The id a chitin text `cake revoke delegation <id>` names, if that is the whole text.
pub fn revoke_order(text: &str) -> Option<&str> {
    text.strip_prefix("cake revoke delegation ").filter(|id| valid_id(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: [u8; 32] = [7; 32];
    const AGENT: [u8; 32] = [9; 32];
    const N: &str = "000102030405060708090a0b0c0d0e0f";

    fn s(l: &[&str]) -> Vec<String> {
        l.iter().map(|x| x.to_string()).collect()
    }

    fn signed_by(key: &[u8; 32], mut d: Delegation) -> Delegation {
        d.nonce = N.into();
        let (bytes, _) = se_input_to(DELEGATION_RECIPIENT, &d.text(), &d.nonce);
        d.sig = testkey::sign(key, bytes.as_bytes());
        d
    }

    fn usual(issued: u64) -> Delegation {
        propose(
            &s(&["personal-break-glass", "work-break-glass"]),
            &s(&["empathic"]),
            &Act::DELEGABLE,
            issued,
            30,
        )
        .unwrap()
    }

    #[test]
    fn the_text_says_who_what_where_never_and_when_and_the_prompt_shows_it_whole() {
        let d = usual(DELEGATION_NOT_BEFORE);
        assert_eq!(
            d.text(),
            "cake: serve orders from personal-break-glass, work-break-glass may push slice branches, open PRs, edit PRs, mark PRs ready, set labels, change stacks in empathic. Never merge, close, delete, push a wip or ask or assign anyone. From now, 2026-12-12 00:00:00, to 2027-01-11 00:00:00 UTC."
        );
        assert!(d.text().chars().count() <= DELEGATION_TEXT_MAX);
    }

    #[test]
    fn what_notifies_a_person_or_pushes_a_wip_is_never_delegated() {
        for a in [Act::Reviewers, Act::Assignees, Act::PushWip] {
            let e = propose(&s(&["seat"]), &s(&["empathic"]), &[a], 0, 30).unwrap_err();
            assert!(format!("{e:#}").contains("never delegated"), "{e:#}");
        }
        let d = usual(1000);
        assert!(d.allows(&Act::DELEGABLE).is_ok());
        let e = d.allows(&[Act::OpenPrs, Act::Reviewers]).unwrap_err().to_string();
        assert!(e.contains("ask or unask reviewers") && e.contains("never delegated"), "{e}");
        let narrow = propose(&s(&["seat"]), &s(&["empathic"]), &[Act::OpenPrs], 0, 30).unwrap();
        let e = narrow.allows(&[Act::PushSlices]).unwrap_err().to_string();
        assert!(e.contains("does not say it may"), "{e}");
    }

    #[test]
    fn a_proposal_is_refused_when_malformed_too_long_or_too_wide() {
        let p = |from: &[&str], repos: &[&str], days: u64| propose(&s(from), &s(repos), &[Act::OpenPrs], 0, days);
        assert!(p(&["seat"], &["empathic"], 31).is_err());
        assert!(p(&["seat"], &["empathic"], 0).is_err());
        assert!(p(&[], &["empathic"], 30).is_err());
        assert!(p(&["bobby"], &["empathic"], 30).is_err());
        assert!(p(&["Seat"], &["empathic"], 30).is_err());
        assert!(p(&["seat", "seat"], &["empathic"], 30).is_err());
        assert!(p(&["seat"], &["empathic", "Empathic"], 30).is_err());
        assert!(p(&["seat"], &["a/b/c"], 30).is_err());
        assert!(p(&["seat"], &[".."], 30).is_err());
        let long: Vec<String> = (0..8).map(|i| format!("a-seat-with-a-long-name-{i}")).collect();
        let e = propose(&long, &s(&["empathic"]), &Act::DELEGABLE, 0, 30).unwrap_err();
        assert!(format!("{e:#}").contains("shows at most"), "{e:#}");
    }

    #[test]
    fn it_counts_only_signed_by_the_root_unchanged_in_date_and_not_before_the_floor_or_revoked() {
        let root = testkey::spki(&ROOT);
        let d = signed_by(&ROOT, usual(1000));
        let end = 1000 + 30 * 86_400;
        d.verify(&root, 1000, 1, &[]).unwrap();
        d.verify(&root, end - 1, 1000, &[]).unwrap();
        let no = |d: &Delegation, now: u64, floor: u64, rev: &[String]| d.verify(&root, now, floor, rev).unwrap_err().to_string();
        assert!(no(&d, end, 1, &[]).contains("expired"));
        assert!(no(&d, 900, 1, &[]).contains("future"));
        assert!(no(&d, 2000, 1001, &[]).contains("revoked"));
        assert!(no(&d, 2000, 1, &[d.id()]).contains("revoked"));
        // anything changed after signing
        let mut later = d.clone();
        later.expires += 86_400;
        assert!(later.verify(&root, 2000, 1, &[]).is_err());
        let mut more = d.clone();
        more.from.push("another-seat".into());
        assert!(more.verify(&root, 2000, 1, &[]).is_err());
        let mut wider = d.clone();
        wider.repos = s(&["bdelanghe"]);
        assert!(wider.verify(&root, 2000, 1, &[]).is_err());
        let mut fewer = d.clone();
        fewer.acts.pop();
        assert!(fewer.verify(&root, 2000, 1, &[]).is_err());
        // an agent's own delegation; a grant's or a landing's signature over the same text
        assert!(signed_by(&AGENT, usual(1000)).verify(&root, 2000, 1, &[]).is_err());
        let mut grant = d.clone();
        grant.sig = testkey::sign(&ROOT, se_input_to(GRANT_RECIPIENT, &d.text(), &d.nonce).0.as_bytes());
        assert!(grant.verify(&root, 2000, 1, &[]).is_err());
        let mut landing = d.clone();
        landing.sig = testkey::sign(&ROOT, se_input(&d.text(), &d.nonce).0.as_bytes());
        assert!(landing.verify(&root, 2000, 1, &[]).is_err());
        // a signed delegation that names a never-delegated act still does not count
        let mut never = usual(1000);
        never.acts.push(Act::Reviewers);
        assert!(signed_by(&ROOT, never).verify(&root, 2000, 1, &[]).is_err());
    }

    #[test]
    fn it_covers_its_seats_and_repositories_only() {
        let d = usual(1000);
        d.covers("work-break-glass", "empathic/clax").unwrap();
        d.covers("work-break-glass", "Empathic/Clax").unwrap();
        assert!(d.covers("personal-desktop", "empathic/clax").is_err());
        assert!(d.covers("work-break-glass", "bdelanghe/home").is_err());
        assert!(d.covers("work-break-glass", "empathic-fork/clax").is_err());
        let one = propose(&s(&["seat"]), &s(&["empathic/clax"]), &[Act::OpenPrs], 0, 30).unwrap();
        one.covers("seat", "empathic/clax").unwrap();
        assert!(one.covers("seat", "empathic/facto").is_err());
    }

    #[test]
    fn revoking_is_a_line_and_needs_no_signature() {
        let dir = tempfile::tempdir().unwrap();
        let f = revoked_file(dir.path());
        assert!(revoked(&f).is_empty());
        revoke(&f, "0123456789abcdef").unwrap();
        revoke(&f, "0123456789abcdef").unwrap();
        assert!(revoke(&f, "not-an-id").is_err());
        assert_eq!(revoked(&f), s(&["0123456789abcdef"]));
        assert_eq!(revoke_order("cake revoke delegation 0123456789abcdef"), Some("0123456789abcdef"));
        assert_eq!(revoke_order("cake revoke delegation 0123456789abcdef now"), None);
        assert_eq!(revoke_order("cake revoke delegation xyz"), None);
    }

    #[test]
    fn acts_round_trip_by_name() {
        for a in [Act::PushSlices, Act::OpenPrs, Act::EditPrs, Act::MarkReady, Act::Labels, Act::Stacks, Act::Reviewers, Act::Assignees, Act::PushWip] {
            assert_eq!(Act::parse(a.name()), Some(a));
            assert_eq!(serde_json::to_value(a).unwrap(), serde_json::Value::String(a.name().into()));
        }
        assert_eq!(Act::parse("merge"), None);
    }
}
