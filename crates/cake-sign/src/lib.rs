//! Bobby's signature over ONE landing, obtained and verified by cake itself.
//!
//! `cake land` computes the exact call it would send (repo, PR number, head sha, merge method) and
//! turns it into one line of text, the [`Statement`]. Nothing merges on an `empathic/*` repository
//! until Bobby has signed exactly that line, and the signature must prove he was there:
//!
//! - Touch ID: the Secure Enclave signer (`chitin-se sign bobby`, a P-256 key that needs a finger
//!   for every signature) signs the line; the prompt shows it. See [`touch_id`].
//! - A passkey, when he is away from the Mac: one https link shows the line and asks the passkey
//!   for an assertion whose challenge is derived from it. See [`serve`] and [`verify_passkey`].
//!
//! Both are verified here against ONE root, Bobby's public key compiled into this crate
//! ([`BOBBY_SPKI`]). A passkey counts only if that key endorsed it (the endorsement
//! `chitin webauthn register` made with Touch ID). The signer program, the credentials file, the
//! relying party and every file under the state directory are untrusted input: whoever can write
//! them can make cake refuse, never make it land. An agent can prepare a request and print the
//! link; it cannot produce the signature.
//!
//! The byte formats are chitin's, so the same signer, the same prompt text and the same registered
//! passkeys work: the Touch ID input is chitin's five canonical lines for a `say`, the endorsement
//! is chitin's `webauthn_register` statement, and the assertion checks are those of chitin's
//! `src/webauthn.ts`. The passkey challenge has cake's own domain tag, so an assertion made for a
//! chitin message can never approve a landing, nor the other way round.

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64U};
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::pkcs8::DecodePublicKey;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};

pub mod delegation;
pub mod serve;

/// Whose signature lands a slice.
pub const BOBBY: &str = "bobby";
/// Bobby's Secure Enclave public key (base64 SPKI DER, P-256): the one trust root. It is the
/// `publicKey` of the `bobby` seat in bdelanghe/home `hosts/chitin-pubkeys.nix`. Rotating the key
/// means changing this line and releasing cake.
pub const BOBBY_SPKI: &str = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEv8FkxMEK0d3GWoTGcmz7UdqJmqn9WwoIble5btH/fM1kY9SGphfex9Mw3Idq29QBo4U2kWp0Gho+hEhzgE4nmw==";
/// The recipient line of the Touch ID input: names what the signature is for in the prompt.
pub const SE_RECIPIENT: &str = "cake-land";
/// How a statement's text ends when the merge bypasses the branch's rules, and only then: the
/// text otherwise ends with the 40 hex digits of the head.
pub const BYPASS_WORDS: &str = ", bypassing branch rules";
/// The domain tag of the passkey challenge.
pub const PASSKEY_TAG: &str = "cake-land-sign.v1";
/// The sign page accepts an assertion this long after it issued the challenge.
pub const CHALLENGE_MAX_AGE: u64 = 5 * 60;
/// `land` uses a stored passkey signature no later than the page would have accepted it: the
/// same five minutes from the challenge's issue. This, not the used-list, is what bounds a copy.
pub const PROOF_MAX_AGE: u64 = CHALLENGE_MAX_AGE;

fn sha256(b: &[u8]) -> [u8; 32] {
    Sha256::digest(b).into()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The root public key. Always [`BOBBY_SPKI`] in a packaged build; a build with the `test-signers`
/// feature (tests only) takes `CAKE_TEST_ROOT_SPKI` instead when it is set.
pub fn root_spki() -> String {
    #[cfg(feature = "test-signers")]
    if let Ok(k) = std::env::var("CAKE_TEST_ROOT_SPKI") {
        return k;
    }
    BOBBY_SPKI.to_string()
}

/// `owner/name` exactly as GitHub writes one, lowercased: an owner of letters, digits and inner
/// hyphens (at most 39), a name of letters, digits, `.`, `_` and `-` (at most 100) that is not
/// `.` or `..`. Nothing encoded, no extra segment, no space.
pub fn repo_name(repo: &str) -> Result<String> {
    let ok = repo.split_once('/').is_some_and(|(o, n)| {
        !o.is_empty()
            && o.len() <= 39
            && o.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            && !o.starts_with('-')
            && !o.ends_with('-')
            && !n.is_empty()
            && n.len() <= 100
            && n.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            && n != "."
            && n != ".."
    });
    ensure!(ok, "`{repo}` is not a repository's owner/name");
    Ok(repo.to_ascii_lowercase())
}

/// What one merge call does: everything about it that Bobby signs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Statement {
    pub repo: String,
    pub pr: u64,
    pub head: String,
    pub method: String,
    /// the branch the PR merges into
    pub base: String,
    /// whether the call asks GitHub to bypass the branch's rules
    pub bypass: bool,
}

impl Statement {
    /// Refuses anything that would make the text ambiguous: the repo is `owner/name` in GitHub's
    /// characters, the head a full lowercase 40-hex sha, the method one of GitHub's three, the
    /// base a plain branch name.
    pub fn new(
        repo: &str,
        pr: u64,
        head: &str,
        method: &str,
        base: &str,
        bypass: bool,
    ) -> Result<Statement> {
        let repo = repo_name(repo).context("cannot sign for it")?;
        ensure!(
            !base.is_empty()
                && base.len() <= 100
                && base
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-/".contains(&c))
                && !base.contains("..")
                && !base.starts_with('/')
                && !base.ends_with('/'),
            "cannot sign for base branch `{base}`"
        );
        ensure!(pr > 0, "cannot sign for PR number 0");
        ensure!(
            head.len() == 40 && head.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')),
            "cannot sign for head `{head}`: not a full 40-hex commit sha"
        );
        ensure!(
            matches!(method, "squash" | "merge" | "rebase"),
            "cannot sign for merge method `{method}`"
        );
        Ok(Statement {
            repo,
            pr,
            head: head.into(),
            method: method.into(),
            base: base.into(),
            bypass,
        })
    }

    /// The one line that is shown, signed and verified. Short enough for a Touch ID prompt to show
    /// it whole. A bypass of the branch's rules is said in words, so a signature over a plain
    /// merge is not one over a bypassing merge.
    pub fn text(&self) -> String {
        format!(
            "cake land: {}-merge {}#{} into {} at head {}{}",
            self.method,
            self.repo,
            self.pr,
            self.base,
            self.head,
            if self.bypass { BYPASS_WORDS } else { "" }
        )
    }

    /// Whether the pull request GitHub returns (`GET /repos/{repo}/pulls/{n}`) is still the one
    /// this statement names: open, the same number, in the same repository as GitHub itself names
    /// it, on the same base branch, at the same head.
    pub fn matches(&self, pr: &Value) -> Result<()> {
        let s = |v: &Value| v.as_str().unwrap_or("").to_string();
        ensure!(
            pr["number"].as_u64() == Some(self.pr),
            "GitHub returned pull request {}, not #{}",
            pr["number"],
            self.pr
        );
        let theirs = s(&pr["base"]["repo"]["full_name"]);
        ensure!(
            theirs.eq_ignore_ascii_case(&self.repo),
            "GitHub names this pull request's repository `{theirs}`, not `{}`",
            self.repo
        );
        ensure!(pr["state"] == "open", "the pull request is {}, not open", pr["state"]);
        ensure!(
            s(&pr["base"]["ref"]) == self.base,
            "the pull request is on base `{}`, not `{}`",
            s(&pr["base"]["ref"]),
            self.base
        );
        ensure!(
            s(&pr["head"]["sha"]) == self.head,
            "the pull request's head is {}, not {}",
            s(&pr["head"]["sha"]),
            self.head
        );
        Ok(())
    }

    /// The name of this statement's signing request: 16 hex of the sha256 of the text.
    pub fn id(&self) -> String {
        hex(&sha256(self.text().as_bytes()))[..16].to_string()
    }
}

/// A verified signature, as it goes into the audit record. `evidence` holds what is needed to
/// verify it again from the record alone, with nothing but the root public key.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Proof {
    /// `touch-id` or `passkey`
    pub by: String,
    pub signer: String,
    pub text: String,
    /// short name for the commit message: `touch-id:<16 hex>` or `passkey:<16 hex>`
    pub reference: String,
    pub evidence: Value,
    /// Set on every passkey signature: the line that says a passkey (not Touch ID at the machine)
    /// approved this, which one, and under which grant. It is printed where the landing runs and
    /// kept in the audit record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

fn verify_spki(spki_b64: &str, bytes: &[u8], sig_b64: &str) -> Result<()> {
    let der = B64.decode(spki_b64.trim()).context("the root public key is not base64")?;
    let key = VerifyingKey::from_public_key_der(&der)
        .map_err(|_| anyhow!("the root public key is not a P-256 SPKI key"))?;
    let sig = B64
        .decode(sig_b64.trim())
        .ok()
        .and_then(|b| Signature::from_der(&b).ok())
        .ok_or_else(|| anyhow!("not a base64 DER ECDSA signature"))?;
    key.verify(bytes, &sig)
        .map_err(|_| anyhow!("the signature does not verify against Bobby's key"))
}

// ---- Touch ID -------------------------------------------------------------------------------

/// The bytes the Secure Enclave signs and the JSON it shows from: chitin's canonical five lines
/// for a `say` from bobby to `cake-land` whose only field is the text.
pub fn se_input(text: &str, nonce: &str) -> (String, String) {
    se_input_to(SE_RECIPIENT, text, nonce)
}

/// As [`se_input`], for a `say` to `recipient`: the recipient is in the signed bytes, so a
/// signature for one purpose is not one for another.
pub fn se_input_to(recipient: &str, text: &str, nonce: &str) -> (String, String) {
    let fields = serde_json::to_string(&[text]).expect("a string array");
    let bytes = format!(
        "say\n{BOBBY}\n{recipient}\n{nonce}\n{}",
        hex(&sha256(fields.as_bytes()))
    );
    (bytes, fields)
}

/// A Touch ID signature over exactly `text`, or the reason it is refused.
pub fn verify_touch_id(root: &str, text: &str, nonce: &str, sig: &str) -> Result<Proof> {
    ensure!(
        nonce.len() >= 16 && nonce.bytes().all(|c| c.is_ascii_hexdigit()),
        "bad nonce"
    );
    let (bytes, _) = se_input(text, nonce);
    verify_spki(root, bytes.as_bytes(), sig)?;
    Ok(Proof {
        by: "touch-id".into(),
        signer: BOBBY.into(),
        text: text.into(),
        reference: format!("touch-id:{}", &hex(&sha256(sig.trim().as_bytes()))[..16]),
        evidence: json!({ "nonce": nonce, "sig": sig.trim() }),
        notice: None,
    })
}

pub enum Touch {
    Signed(Proof),
    /// Touch ID was shown and not completed (the signer's exit 2)
    Cancelled(String),
    /// no signer here, or it failed before asking
    Unavailable(String),
}

fn nonce() -> Result<String> {
    use std::io::Read;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(hex(&b))
}

/// Ask the Secure Enclave signer for Bobby's signature over `text` and verify it. The signer is
/// any program with `chitin-se`'s interface; it is not trusted, its answer is checked against
/// `root`. An answer that does not verify is an error, not a fall-through to another path.
///
/// A text the prompt cannot show whole is refused before the signer starts: it would hide part of
/// what is signed, and a stricter signer refuses it with no prompt.
pub fn touch_id(signer: &str, root: &str, text: &str) -> Result<Touch> {
    let n = text.chars().count();
    ensure!(
        n <= GRANT_TEXT_MAX,
        "not signed: the landing's text is {n} characters and the Touch ID prompt shows at most {GRANT_TEXT_MAX} whole. The repository or base branch name is too long; nothing was asked and nothing was sent"
    );
    Ok(match se_sign(signer, SE_RECIPIENT, text)? {
        Se::Signed { nonce, sig } => {
            let p = verify_touch_id(root, text, &nonce, &sig)
                .context("the Touch ID signer answered, but not with Bobby's signature over this text")?;
            Touch::Signed(p)
        }
        Se::Cancelled(e) => Touch::Cancelled(e),
        Se::Unavailable(e) => Touch::Unavailable(e),
    })
}

/// What the Secure Enclave signer answered, not yet verified.
enum Se {
    Signed { nonce: String, sig: String },
    Cancelled(String),
    Unavailable(String),
}

/// Run the signer once for a `say` to `recipient` whose one field is `text`.
fn se_sign(signer: &str, recipient: &str, text: &str) -> Result<Se> {
    let n = nonce()?;
    let (bytes, fields) = se_input_to(recipient, text, &n);
    let mut child = match std::process::Command::new(signer)
        .args(["sign", BOBBY])
        .env("CHITIN_SIGN_FIELDS", &fields)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return Ok(Se::Unavailable(format!("{signer}: {e}"))),
    };
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(bytes.as_bytes());
    }
    let out = child.wait_with_output()?;
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Ok(match out.status.code() {
        Some(0) => Se::Signed {
            nonce: n,
            sig: String::from_utf8_lossy(&out.stdout).trim().to_string(),
        },
        Some(2) => Se::Cancelled(err),
        _ => Se::Unavailable(err),
    })
}

// ---- Passkey --------------------------------------------------------------------------------

/// One registered passkey, as `chitin webauthn register` wrote it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Credential {
    pub id: String,
    pub cose: String,
    #[serde(default)]
    pub label: String,
    pub added: String,
    pub nonce: String,
    pub endorsement: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rp {
    pub rp_id: String,
    pub origin: String,
}

impl Rp {
    /// The relying party of an https origin: its host.
    pub fn of_origin(origin: &str) -> Result<Rp> {
        let host = origin
            .strip_prefix("https://")
            .filter(|h| {
                !h.is_empty()
                    && h.bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b".-".contains(&c))
            })
            .ok_or_else(|| anyhow!("the sign page origin must be https://<host>, not `{origin}`"))?;
        Ok(Rp {
            rp_id: host.into(),
            origin: origin.into(),
        })
    }
}

/// The passkeys that count: each endorsed by the root for this relying party.
pub struct Passkeys {
    pub rp: Rp,
    pub keys: Vec<(String, VerifyingKey)>,
    /// the grant these count under; `None` only for a set that was not checked against one,
    /// which [`Config::passkeys`] never returns
    pub under: Option<Under>,
}

fn cbor_head(b: &[u8], p: &mut usize) -> Result<(u8, u64)> {
    let ib = *b.get(*p).ok_or_else(|| anyhow!("COSE key: truncated"))?;
    *p += 1;
    let n = match ib & 31 {
        i @ 0..=23 => return Ok((ib >> 5, i as u64)),
        24 => 1,
        25 => 2,
        26 => 4,
        _ => bail!("COSE key: unsupported length"),
    };
    let s = b
        .get(*p..*p + n)
        .ok_or_else(|| anyhow!("COSE key: truncated"))?;
    *p += n;
    Ok((ib >> 5, s.iter().fold(0u64, |a, x| (a << 8) | *x as u64)))
}

/// The P-256 key in a COSE_Key: kty EC2 (2), alg ES256 (-7), crv P-256 (1), 32-byte x and y.
/// Anything else is refused.
pub fn cose_p256(cose: &[u8]) -> Result<VerifyingKey> {
    let mut p = 0;
    let (major, n) = cbor_head(cose, &mut p)?;
    ensure!(major == 5 && n <= 16, "COSE key: not a small map");
    let (mut kty, mut alg, mut crv, mut x, mut y) = (None, None, None, None, None);
    let mut seen = std::collections::BTreeSet::new();
    let int = |major: u8, a: u64| -> Result<i64> {
        ensure!(a < 1 << 31, "COSE key: integer too large");
        Ok(if major == 0 { a as i64 } else { -1 - a as i64 })
    };
    for _ in 0..n {
        let (km, ka) = cbor_head(cose, &mut p)?;
        ensure!(km <= 1, "COSE key: map key must be an integer");
        let k = int(km, ka)?;
        ensure!(seen.insert(k), "COSE key: duplicate map key");
        let (vm, va) = cbor_head(cose, &mut p)?;
        match vm {
            0 | 1 => {
                let v = int(vm, va)?;
                match k {
                    1 => kty = Some(v),
                    3 => alg = Some(v),
                    -1 => crv = Some(v),
                    _ => {}
                }
            }
            2 | 3 => {
                let end = p
                    .checked_add(va as usize)
                    .filter(|e| *e <= cose.len())
                    .ok_or_else(|| anyhow!("COSE key: truncated"))?;
                if vm == 2 && k == -2 {
                    x = Some(&cose[p..end]);
                } else if vm == 2 && k == -3 {
                    y = Some(&cose[p..end]);
                }
                p = end;
            }
            _ => bail!("COSE key: unsupported value"),
        }
    }
    ensure!(p == cose.len(), "COSE key: trailing bytes");
    ensure!(
        kty == Some(2) && alg == Some(-7) && crv == Some(1),
        "COSE key: only ES256 on P-256 (kty 2, alg -7, crv 1)"
    );
    let (Some(x), Some(y)) = (x, y) else {
        bail!("COSE key: no x/y")
    };
    ensure!(x.len() == 32 && y.len() == 32, "COSE key: bad x/y");
    let mut sec1 = vec![4u8];
    sec1.extend_from_slice(x);
    sec1.extend_from_slice(y);
    VerifyingKey::from_sec1_bytes(&sec1).map_err(|_| anyhow!("COSE key: not a point on P-256"))
}

/// The statement the root key signed to register a passkey (chitin `endorsementInput`).
pub fn endorsement_input(rp: &Rp, c: &Credential) -> String {
    let fields = serde_json::to_string(&[&c.id, &c.cose, &rp.origin, &c.label, &c.added])
        .expect("a string array");
    format!(
        "webauthn_register\n{BOBBY}\n{}\n{}\n{}",
        rp.rp_id,
        c.nonce,
        hex(&sha256(fields.as_bytes()))
    )
}

/// The key of `c`, if the root endorsed exactly this credential (id, key, label) for `rp`.
fn endorsed(root: &str, rp: &Rp, c: &Credential) -> Option<VerifyingKey> {
    verify_spki(root, endorsement_input(rp, c).as_bytes(), &c.endorsement).ok()?;
    B64U.decode(&c.cose).ok().and_then(|b| cose_p256(&b).ok())
}

/// The credentials among `creds` that the root endorsed for `rp`, each as registered, in file
/// order, the same id and key once.
pub fn endorsed_credentials(root: &str, rp: &Rp, creds: &[Credential]) -> Vec<Credential> {
    let mut out: Vec<Credential> = Vec::new();
    for c in creds {
        if endorsed(root, rp, c).is_some() && !out.iter().any(|o| o.id == c.id && o.cose == c.cose) {
            out.push(c.clone());
        }
    }
    out
}

/// Keep the credentials the root endorsed for `rp`; drop the rest silently (a file anyone can
/// write grants nothing). This is chitin's registration alone: which of them may approve a
/// landing is [`granted`].
pub fn passkeys(root: &str, rp: &Rp, creds: &[Credential]) -> Passkeys {
    let mut keys: Vec<(String, VerifyingKey)> = Vec::new();
    for c in creds.iter().take(16) {
        if keys.iter().any(|(id, _)| *id == c.id) {
            continue;
        }
        if let Some(k) = endorsed(root, rp, c) {
            keys.push((c.id.clone(), k));
        }
    }
    Passkeys {
        rp: rp.clone(),
        keys,
        under: None,
    }
}

// ---- The grant: which passkeys may approve a landing, and until when ---------------------------

/// The recipient line of the Touch ID input for a grant: not [`SE_RECIPIENT`], so a signature
/// that lands a pull request is never one that grants, nor the other way round.
pub const GRANT_RECIPIENT: &str = "cake-land-passkeys";
/// A grant issued before this moment (unix seconds; 2026-12-09 00:00:00 UTC) counts for nothing.
/// Raising it to the present and releasing cake is the revocation that nothing on disk undoes:
/// the issue time is in the text Bobby signed, and a grant dated later than the clock is refused,
/// so every grant that counted before the raise is below it, whatever file is kept, deleted or
/// put back. Bobby then signs a new grant.
///
/// What it does not end: a grant signed with a start still ahead of the raise. Nothing here
/// records when a grant was really signed, only the start its text says, so a grant Bobby was
/// brought to sign for a later date is refused until that date and counts from then on, above
/// any floor set before it. cake itself only ever proposes a grant that starts now, and the text
/// says "From now" before the start so that a later one reads wrong in the prompt.
pub const GRANT_NOT_BEFORE: u64 = 1_796_774_400;
/// A grant lasts at most this long from its issue, whatever it says: 90 days.
pub const GRANT_MAX_LIFE: u64 = 90 * 24 * 60 * 60;
/// A grant's text is at most this long. The Touch ID signer shows a message whole only up to
/// 300 characters (chitin-se shows the first 200 and the last 100 of a longer one and hides the
/// middle), and what Bobby signs here he must be able to read from start to end.
pub const GRANT_TEXT_MAX: usize = 300;
/// The label of a passkey as the prompt shows it is at most this long.
const LABEL_SHOWN: usize = 16;
/// How many of those are the label's first characters when it is longer; the rest, after `..`,
/// are its last.
const LABEL_HEAD: usize = 8;

/// The floor a grant's issue time is held to. Always [`GRANT_NOT_BEFORE`] in a packaged build; a
/// build with the `test-signers` feature (tests only) takes `CAKE_TEST_GRANT_NOT_BEFORE` instead
/// when it is set.
pub fn grant_not_before() -> u64 {
    #[cfg(feature = "test-signers")]
    if let Some(t) = std::env::var("CAKE_TEST_GRANT_NOT_BEFORE").ok().and_then(|v| v.parse().ok()) {
        return t;
    }
    GRANT_NOT_BEFORE
}

/// One passkey a grant names: the credential exactly as chitin registered it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Granted {
    pub id: String,
    pub cose: String,
    #[serde(default)]
    pub label: String,
}

/// Bobby's Touch ID signature saying which passkeys may approve landing pull requests, from
/// when and until when. A passkey chitin registered (for approving queued messages) approves no
/// landing until a grant names it: registering never said "may merge".
///
/// The file is the user's and anyone can write it; it counts only by its signature. An older
/// grant Bobby signed, put back in its place, counts again until it expires or
/// [`GRANT_NOT_BEFORE`] passes its issue time, and no longer: signing a newer grant does not by
/// itself end an older one.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Grant {
    /// unix seconds
    pub issued: u64,
    pub expires: u64,
    pub rp_id: String,
    pub passkeys: Vec<Granted>,
    /// what changed since the grant before, in words; part of the signed text
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub nonce: String,
    #[serde(default)]
    pub sig: String,
}

/// `(year, month, day)` (UTC) of a unix time.
fn civil(unix: u64) -> (i64, i64, i64) {
    // days since 1970-01-01 to a civil date (Howard Hinnant's algorithm)
    let z = (unix / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `YYYY-MM-DD` of a unix time, in UTC.
pub fn date(unix: u64) -> String {
    let (y, m, d) = civil(unix);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `YYYY-MM-DD HH:MM:SS` of a unix time, in UTC. Whoever prints it says "UTC" after it.
pub fn stamp(unix: u64) -> String {
    let s = unix % 86_400;
    format!("{} {:02}:{:02}:{:02}", date(unix), s / 3600, s % 3600 / 60, s % 60)
}

impl Granted {
    pub fn of(c: &Credential) -> Granted {
        Granted {
            id: c.id.clone(),
            cose: c.cose.clone(),
            label: c.label.clone(),
        }
    }

    /// Eight hex digits that tell this passkey (its id and its key) from another with the same
    /// label. Shown beside the label wherever cake names a passkey.
    pub fn hash(&self) -> String {
        hex(&sha256(format!("{}\n{}", self.id, self.cose).as_bytes()))[..8].to_string()
    }

    /// The label chitin registered (which the root signed) as the prompt shows it: in plain
    /// characters, runs of spaces as one space (the signer shows them as one), and at most
    /// [`LABEL_SHOWN`] long. A longer label keeps its first [`LABEL_HEAD`] characters and its
    /// last ones around `..`, since device names mostly differ at the end ("... iPhone 15",
    /// "... iPhone 16"). A passkey with no label is called `passkey`. This form is for reading
    /// only: no lookup matches it (see [`choose`]).
    pub fn shown_label(&self) -> String {
        let plain: String = self
            .label
            .trim()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || " -_.'".contains(c) { c } else { '?' })
            .collect();
        let l: Vec<char> = plain.split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ").chars().collect();
        if l.is_empty() {
            "passkey".into()
        } else if l.len() <= LABEL_SHOWN {
            l.into_iter().collect()
        } else {
            let tail = LABEL_SHOWN - LABEL_HEAD - 2;
            format!(
                "{}..{}",
                l[..LABEL_HEAD].iter().collect::<String>(),
                l[l.len() - tail..].iter().collect::<String>()
            )
        }
    }

    /// The name read out in the prompt, the notice and the status: the label, then `#` and the
    /// short hash.
    pub fn name(&self) -> String {
        format!("{} #{}", self.shown_label(), self.hash())
    }
}

/// The passkeys in `list` that share a shown label with another, as one sentence; `None` when
/// every label is its own.
fn same_labels(list: &[Granted]) -> Option<String> {
    let twice: Vec<String> = list
        .iter()
        .filter(|p| list.iter().filter(|q| q.shown_label() == p.shown_label()).count() > 1)
        .map(Granted::name)
        .collect();
    (!twice.is_empty()).then(|| {
        format!(
            "these passkeys would show the same label in the prompt and a grant names each passkey unmistakably: {}. Grant only one of them (name it by its hash, as in `--add '#{}'`), or register the other again under another label",
            twice.join(", "),
            list.iter()
                .find(|p| twice.contains(&p.name()))
                .map(Granted::hash)
                .unwrap_or_default()
        )
    })
}

impl Grant {
    /// The one line Touch ID shows and signs. It leads with how many passkeys, says in words
    /// what they may do, names each by its label and short hash, gives the exact start and end
    /// in UTC and what changed since the grant before, and ends with a digest of the sign page
    /// and the exact list (ids, keys and labels).
    pub fn text(&self) -> String {
        let names: Vec<String> = self.passkeys.iter().map(Granted::name).collect();
        let list: Vec<[&str; 3]> = self
            .passkeys
            .iter()
            .map(|p| [p.id.as_str(), p.cose.as_str(), p.label.as_str()])
            .collect();
        let digest = hex(&sha256(
            serde_json::to_string(&(&self.rp_id, &list))
                .expect("strings")
                .as_bytes(),
        ));
        format!(
            "cake: {} passkey{} may approve landing pull requests, never one bypassing branch rules: {}. From now, {}, to {} UTC. {} ({})",
            self.passkeys.len(),
            if self.passkeys.len() == 1 { "" } else { "s" },
            names.join(", "),
            stamp(self.issued),
            stamp(self.expires),
            self.note,
            &digest[..24]
        )
    }

    /// Bobby signed exactly this grant for `rp`, and it is one cake would have proposed: 1 to
    /// 16 passkeys, each id once and each label once, no longer than [`GRANT_MAX_LIFE`], a text
    /// the Touch ID prompt shows whole. Says nothing about whether it counts now ([`verify`]).
    ///
    /// [`verify`]: Grant::verify
    pub fn signed(&self, root: &str, rp: &Rp) -> Result<()> {
        ensure!(
            !self.passkeys.is_empty() && self.passkeys.len() <= 16,
            "the passkey grant names {} passkeys (1 to 16 are allowed)",
            self.passkeys.len()
        );
        ensure!(
            self.rp_id == rp.rp_id,
            "the passkey grant is for sign page {}, not {}",
            self.rp_id,
            rp.rp_id
        );
        ensure!(
            self.passkeys
                .iter()
                .all(|p| self.passkeys.iter().filter(|q| q.id == p.id).count() == 1),
            "the passkey grant names one passkey id twice"
        );
        if let Some(e) = same_labels(&self.passkeys) {
            bail!("{e}");
        }
        ensure!(
            self.note.len() <= 200
                && self
                    .note
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || " -_.'#:,?".contains(c)),
            "the passkey grant's note of what changed is not plain text"
        );
        ensure!(
            self.expires > self.issued && self.expires - self.issued <= GRANT_MAX_LIFE,
            "the passkey grant would last longer than {} days",
            GRANT_MAX_LIFE / 86_400
        );
        let text = self.text();
        ensure!(
            text.chars().count() <= GRANT_TEXT_MAX,
            "the passkey grant's text is {} characters and the Touch ID prompt shows at most {GRANT_TEXT_MAX} whole: register the passkeys under shorter labels, or grant fewer",
            text.chars().count()
        );
        ensure!(
            self.nonce.len() >= 16 && self.nonce.bytes().all(|c| c.is_ascii_hexdigit()),
            "the passkey grant is not signed"
        );
        let (bytes, _) = se_input_to(GRANT_RECIPIENT, &text, &self.nonce);
        verify_spki(root, bytes.as_bytes(), &self.sig)
            .context("the passkey grant is not signed by Bobby's key")
    }

    /// The grant counts at `now` for `rp`: issued no later than now and not before `not_before`,
    /// not expired, and [`signed`](Grant::signed).
    pub fn verify(&self, root: &str, rp: &Rp, now: u64, not_before: u64) -> Result<()> {
        ensure!(
            self.issued <= now + 60,
            "the passkey grant is dated in the future"
        );
        ensure!(
            self.issued >= not_before,
            "the passkey grant (issued {} UTC) is revoked: this cake counts only grants issued from {} UTC on",
            stamp(self.issued),
            stamp(not_before)
        );
        ensure!(
            now < self.expires,
            "the passkey grant expired at {} UTC",
            stamp(self.expires)
        );
        self.signed(root, rp)
    }
}

/// The grant a set of passkeys counts under, as it goes into the audit record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Under {
    pub issued: u64,
    pub expires: u64,
    /// credential id -> the name the grant gives it (label and short hash)
    pub names: Vec<(String, String)>,
}

/// The passkeys that may approve a landing at `now`: each one a valid grant names, with the key
/// the grant names, where chitin's file holds that same id, key and label endorsed by the root
/// for `rp`. An error when the grant does not count; the message says why and what renews it.
pub fn granted(
    root: &str,
    rp: &Rp,
    creds: &[Credential],
    grant: Option<&Grant>,
    now: u64,
    not_before: u64,
) -> Result<Passkeys> {
    const RENEW: &str = "no passkey may approve a landing until Bobby signs a new grant with Touch ID (`cake passkeys grant`)";
    let g = grant.ok_or_else(|| anyhow!("there is no passkey grant on this machine; {RENEW}"))?;
    g.verify(root, rp, now, not_before)
        .map_err(|e| anyhow!("{e:#}; {RENEW}"))?;
    let (mut keys, mut names) = (Vec::new(), Vec::new());
    for p in &g.passkeys {
        // the key that counts is the one the grant names, and only where that very credential
        // (not another registered under the same id) is endorsed
        let key = creds
            .iter()
            .filter(|c| c.id == p.id && c.cose == p.cose && c.label == p.label)
            .find_map(|c| endorsed(root, rp, c));
        if let Some(k) = key {
            keys.push((p.id.clone(), k));
            names.push((p.id.clone(), p.name()));
        }
    }
    Ok(Passkeys {
        rp: rp.clone(),
        keys,
        under: Some(Under {
            issued: g.issued,
            expires: g.expires,
            names,
        }),
    })
}

/// Which passkeys the next grant names, and the words for what changed.
#[derive(Clone, Debug)]
pub struct Choice {
    pub chosen: Vec<Credential>,
    pub note: String,
}

/// Choose the passkeys of the next grant from `registered` (the credentials chitin holds here
/// that the root endorsed).
///
/// With nothing asked, it is the set of `previous` (the last grant Bobby signed that this cake
/// still takes as a base) and nothing more: a passkey he left out of that grant does not come
/// back because it is still registered. `add` and `drop` each name one passkey, by its short
/// hash, its id, or a label that only one passkey has; `all` asks for every registered one. With
/// no `previous`, something must be asked.
pub fn choose(
    now: u64,
    registered: &[Credential],
    previous: Option<&Grant>,
    all: bool,
    add: &[String],
    drop: &[String],
) -> Result<Choice> {
    let same = |c: &Credential, p: &Granted| c.id == p.id && c.cose == p.cose && c.label == p.label;
    let names = |cs: &[Credential]| -> String {
        if cs.is_empty() {
            "none".into()
        } else {
            cs.iter().map(|c| Granted::of(c).name()).collect::<Vec<_>>().join(", ")
        }
    };
    let pick = |word: &str, pool: &[Credential], of: &str| -> Result<Credential> {
        // A word names a passkey by its hash, its id or its whole label as registered, never
        // by the shortened label the prompt shows: two labels can shorten alike, and whoever
        // can edit the credentials file could then hide one entry so the short form picks the
        // other.
        // A word that starts with `#` names a hash and nothing else, so an id or a label
        // registered as `#<another passkey's hash>` is not picked by it.
        let w = word.trim_start_matches('#');
        let hashed = word.starts_with('#');
        let hit: Vec<&Credential> = pool
            .iter()
            .filter(|c| Granted::of(c).hash() == w || (!hashed && (c.id == word || c.label == word)))
            .collect();
        let short = pool.iter().find(|c| Granted::of(c).shown_label() == word);
        if let (true, Some(c)) = (hit.is_empty(), short) {
            bail!(
                "nothing was asked: `{word}` is a label as cake shortens it, which names no passkey; name the one you mean by its hash, as in `'#{}'` ({})",
                Granted::of(c).hash(),
                names(pool)
            );
        }
        match hit.as_slice() {
            [one] => Ok((*one).clone()),
            [] => bail!("nothing was asked: `{word}` is none of {of} ({})", names(pool)),
            many => bail!(
                "nothing was asked: `{word}` is {} of {of} ({}); name the one you mean by its hash",
                many.len(),
                many.iter().map(|c| Granted::of(c).name()).collect::<Vec<_>>().join(", ")
            ),
        }
    };
    let mut chosen: Vec<Credential> = if all {
        registered.to_vec()
    } else {
        registered
            .iter()
            .filter(|c| previous.is_some_and(|g| g.passkeys.iter().any(|p| same(c, p))))
            .cloned()
            .collect()
    };
    for a in add {
        let c = pick(a, registered, "the passkeys registered and endorsed here")?;
        if !chosen.iter().any(|x| x.id == c.id && x.cose == c.cose) {
            chosen.push(c);
        }
    }
    for d in drop {
        let c = pick(d, &chosen, "the passkeys this grant would name")?;
        chosen.retain(|x| !(x.id == c.id && x.cose == c.cose));
    }
    if chosen.is_empty() {
        bail!(
            "nothing was asked: {}. Registered and endorsed here: {}. Say which may approve a landing: `cake passkeys grant --all` for all of them, or `--add NAME` for each",
            match previous {
                None => "no earlier grant Bobby signed counts here, so there is no set to renew".to_string(),
                Some(_) => "no passkey of the grant on this machine is left in this one".to_string(),
            },
            names(registered)
        );
    }
    let note = match previous {
        None => "No earlier grant counts.".to_string(),
        Some(g) => {
            let new: Vec<String> = chosen
                .iter()
                .filter(|c| !g.passkeys.iter().any(|p| same(c, p)))
                .map(|c| Granted::of(c).name())
                .collect();
            let gone: Vec<String> = g
                .passkeys
                .iter()
                .filter(|p| !chosen.iter().any(|c| same(c, p)))
                .map(Granted::name)
                .collect();
            let mut parts = Vec::new();
            if !new.is_empty() {
                parts.push(format!("New: {}.", new.join(", ")));
            }
            if !gone.is_empty() {
                parts.push(format!("Dropped: {}.", gone.join(", ")));
            }
            // which grant this one renews, by its start: the grant file is the user's file, and
            // an older grant put back in it shows here by its older date
            let base = format!(
                "{}grant of {}",
                if now >= g.expires { "expired " } else { "" },
                &stamp(g.issued)[..16]
            );
            if parts.is_empty() {
                format!("Same as {base}.")
            } else {
                format!("Changes {base}. {}", parts.join(" "))
            }
        }
    };
    Ok(Choice { chosen, note })
}

/// A grant for `choice`, ready for Touch ID: from `now` for `days` days. Refused when two of
/// the passkeys go by one label, or when the text would be longer than the prompt shows whole.
pub fn propose_grant(rp: &Rp, choice: &Choice, now: u64, days: u64) -> Result<Grant> {
    ensure!(
        (1..=GRANT_MAX_LIFE / 86_400).contains(&days),
        "a passkey grant lasts 1 to {} days, not {days}",
        GRANT_MAX_LIFE / 86_400
    );
    ensure!(
        !choice.chosen.is_empty() && choice.chosen.len() <= 16,
        "a passkey grant names 1 to 16 passkeys, not {}",
        choice.chosen.len()
    );
    let g = Grant {
        issued: now,
        expires: now + days * 86_400,
        rp_id: rp.rp_id.clone(),
        passkeys: choice.chosen.iter().map(Granted::of).collect(),
        note: choice.note.clone(),
        nonce: String::new(),
        sig: String::new(),
    };
    if let Some(e) = same_labels(&g.passkeys) {
        bail!("nothing was asked: {e}");
    }
    let n = g.text().chars().count();
    ensure!(
        n <= GRANT_TEXT_MAX,
        "nothing was asked: the grant's text would be {n} characters and the Touch ID prompt shows at most {GRANT_TEXT_MAX} whole. Register the passkeys under shorter labels, or grant fewer"
    );
    Ok(g)
}

/// Ask Touch ID to sign `g` (ONE prompt for the whole list) and check the answer. Only Touch ID
/// grants: a passkey cannot grant itself or another.
pub fn sign_grant(signer: &str, root: &str, rp: &Rp, mut g: Grant) -> Result<Grant> {
    match se_sign(signer, GRANT_RECIPIENT, &g.text())? {
        Se::Signed { nonce, sig } => {
            g.nonce = nonce;
            g.sig = sig;
            g.verify(root, rp, now(), grant_not_before())
                .context("the Touch ID signer answered, but not with a grant that counts")?;
            Ok(g)
        }
        Se::Cancelled(e) => bail!("not granted: Touch ID was not completed ({e}); nothing changed"),
        Se::Unavailable(e) => bail!("not granted: Touch ID is not available ({e}); nothing changed"),
    }
}

pub fn read_grant(path: &Path) -> Option<Grant> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

pub fn write_grant(path: &Path, g: &Grant) -> Result<()> {
    write_atomic(path, g)
}

/// The WebAuthn challenge for one statement text issued at `iat` (unix seconds).
pub fn challenge(text: &str, iat: u64) -> [u8; 32] {
    sha256(format!("{PASSKEY_TAG}\n{text}\n{iat}").as_bytes())
}

/// What the browser's `navigator.credentials.get` answered, base64url: the credential id, the
/// authenticatorData, the clientDataJSON and the signature.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Assertion {
    pub id: String,
    pub ad: String,
    pub cd: String,
    pub s: String,
}

pub const FLAG_UP: u8 = 0x01;
pub const FLAG_UV: u8 = 0x04;

/// chitin's `verifyAssertion`: an endorsed credential, type `webauthn.get`, this challenge, this
/// origin, this relying party, user present AND verified (Face ID, Touch ID or the device PIN),
/// and the ES256 signature over `authenticatorData || sha256(clientDataJSON)`.
pub fn verify_assertion(pk: &Passkeys, challenge: &[u8], a: &Assertion) -> Result<()> {
    let key = pk
        .keys
        .iter()
        .find(|(id, _)| *id == a.id)
        .map(|(_, k)| k)
        .ok_or_else(|| anyhow!("unknown passkey: not one Bobby's key endorsed"))?;
    let dec = |s: &str| {
        B64U.decode(s)
            .map_err(|_| anyhow!("assertion is not base64url"))
    };
    let (ad, cd_bytes, s) = (dec(&a.ad)?, dec(&a.cd)?, dec(&a.s)?);
    let cd: Value =
        serde_json::from_slice(&cd_bytes).map_err(|_| anyhow!("clientDataJSON is not JSON"))?;
    ensure!(
        cd["type"] == "webauthn.get",
        "clientDataJSON.type is {}, not webauthn.get",
        cd["type"]
    );
    ensure!(
        cd["challenge"].as_str() == Some(B64U.encode(challenge).as_str()),
        "the passkey signed a different challenge: not this repo, PR and head"
    );
    ensure!(
        cd["origin"].as_str() == Some(pk.rp.origin.as_str()),
        "origin {} is not {}",
        cd["origin"],
        pk.rp.origin
    );
    ensure!(cd["crossOrigin"] != true, "cross-origin assertion");
    ensure!(ad.len() >= 37, "authenticatorData too short");
    ensure!(
        ad[..32] == sha256(pk.rp.rp_id.as_bytes()),
        "rpId is not {}",
        pk.rp.rp_id
    );
    ensure!(ad[32] & FLAG_UP != 0, "user presence (UP) not set");
    ensure!(ad[32] & FLAG_UV != 0, "user verification (UV) not set");
    let mut signed = ad.clone();
    signed.extend_from_slice(&sha256(&cd_bytes));
    let sig = Signature::from_der(&s).map_err(|_| anyhow!("bad assertion signature"))?;
    key.verify(&signed, &sig)
        .map_err(|_| anyhow!("bad assertion signature"))
}

/// A passkey signature as the sign page stores it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PasskeyProof {
    pub iat: u64,
    pub assertion: Assertion,
}

/// A passkey signature over exactly `text`, no older than `max_age` seconds at `now`.
pub fn verify_passkey(
    pk: &Passkeys,
    text: &str,
    p: &PasskeyProof,
    now: u64,
    max_age: u64,
) -> Result<Proof> {
    // Checked here as well as where a request is made and served: whatever the caller did, a
    // passkey signature is never proof for a landing that bypasses branch rules.
    ensure!(
        !text.ends_with(BYPASS_WORDS),
        "a landing that bypasses branch rules is signed with Touch ID only, never a passkey"
    );
    // and never for a set of passkeys that was not checked against a grant
    let u = pk
        .under
        .as_ref()
        .ok_or_else(|| anyhow!("no passkey grant was checked: a passkey approves a landing only under a grant"))?;
    ensure!(p.iat <= now + 60, "the passkey signature is dated in the future");
    ensure!(
        now.saturating_sub(p.iat) <= max_age,
        "the passkey signature is older than {max_age} s"
    );
    verify_assertion(pk, &challenge(text, p.iat), &p.assertion)?;
    let id = &p.assertion.id;
    let name = u
        .names
        .iter()
        .find(|(i, _)| i == id)
        .map(|(_, n)| n.clone())
        .ok_or_else(|| anyhow!("unknown passkey: not one the grant names"))?;
    let grant = json!({ "issued": u.issued, "expires": u.expires });
    let under = format!(
        "grant issued {} UTC, good until {} UTC",
        stamp(u.issued),
        stamp(u.expires)
    );
    Ok(Proof {
        by: "passkey".into(),
        signer: BOBBY.into(),
        text: text.into(),
        reference: format!(
            "passkey:{}",
            &hex(&sha256(p.assertion.s.as_bytes()))[..16]
        ),
        evidence: json!({
            "iat": p.iat,
            "rpId": pk.rp.rp_id,
            "assertion": p.assertion,
            "passkey": name,
            "grant": grant,
        }),
        notice: Some(format!(
            "NOTICE: a passkey, not Touch ID at this machine, approved this: {text}. Passkey: {name} ({under}). If this was not Bobby: raise GRANT_NOT_BEFORE in cake-sign to now and release cake, which ends every grant whose start has passed (not one signed with a start still ahead)."
        )),
    })
}

// ---- Where things are on this machine (all of it untrusted) ----------------------------------

/// The signer program, the relying party, the registered passkeys and the sign page's address.
/// Read from the `bobby` seat file chitin already uses, each overridable by an environment
/// variable. None of it is trusted: a wrong value makes verification fail.
#[derive(Clone, Debug)]
pub struct Config {
    pub signer: Option<String>,
    pub rp: Option<Rp>,
    pub credentials: PathBuf,
    /// the sign page's base URL; a request's link is `<url>/<id>`
    pub url: Option<String>,
    /// the passkey grant ([`Grant`]): `CAKE_SIGN_GRANT`, else under cake's state
    pub grant: PathBuf,
}

impl Config {
    pub fn load() -> Config {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let home = env("HOME").unwrap_or_default();
        let seat: Value = std::fs::read_to_string(
            env("CAKE_SIGN_SEAT").unwrap_or(format!("{home}/.config/lobby/seats.d/bobby.json")),
        )
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
        // the overlay is either the seat itself or {"seats": {"bobby": ...}}
        let seat = if seat["seats"][BOBBY].is_object() {
            seat["seats"][BOBBY].clone()
        } else if seat[BOBBY].is_object() {
            seat[BOBBY].clone()
        } else {
            seat
        };
        let origin = env("CAKE_SIGN_ORIGIN")
            .or_else(|| seat["webauthn"]["origin"].as_str().map(String::from));
        let rp = origin.as_deref().and_then(|o| Rp::of_origin(o).ok());
        let chitin_state =
            env("CHITIN_STATE_DIR").unwrap_or(format!("{home}/.local/state/chitin"));
        Config {
            signer: env("CAKE_SE_SIGNER").or_else(|| seat["signer"].as_str().map(String::from)),
            url: env("CAKE_SIGN_URL")
                .or_else(|| rp.as_ref().map(|r| format!("{}/cake-sign", r.origin))),
            rp,
            credentials: env("CAKE_SIGN_CREDENTIALS")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    Path::new(&chitin_state).join(format!("webauthn/{BOBBY}.credentials.json"))
                }),
            grant: env("CAKE_SIGN_GRANT").map(PathBuf::from).unwrap_or_else(|| {
                Path::new(&home).join(".local/state/cake/land-sign/passkeys.grant.json")
            }),
        }
    }

    pub fn rp(&self) -> Result<&Rp> {
        self.rp
            .as_ref()
            .ok_or_else(|| anyhow!("no passkey sign page is configured on this machine"))
    }

    /// The passkeys chitin registered here, endorsed or not.
    pub fn registered(&self) -> Vec<Credential> {
        #[derive(Deserialize)]
        struct File {
            credentials: Vec<Credential>,
        }
        std::fs::read_to_string(&self.credentials)
            .ok()
            .and_then(|t| serde_json::from_str::<File>(&t).ok())
            .map(|f| f.credentials)
            .unwrap_or_default()
    }

    /// The passkeys that may approve a landing here and now, or why none may: registered and
    /// endorsed for this sign page, and named in a grant that counts ([`granted`]).
    pub fn passkeys(&self, root: &str) -> Result<Passkeys> {
        granted(
            root,
            self.rp()?,
            &self.registered(),
            read_grant(&self.grant).as_ref(),
            now(),
            grant_not_before(),
        )
    }
}

// ---- Requests and stored passkey signatures ---------------------------------------------------

/// A prepared signing request: what the sign page shows. Anyone may write one; it grants nothing.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub text: String,
    pub statement: Statement,
    pub created: u64,
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn dir(state: &Path) -> PathBuf {
    state.join("land-sign")
}

fn write_atomic(path: &Path, v: &impl Serialize) -> Result<()> {
    std::fs::create_dir_all(path.parent().expect("a file path"))?;
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn write_request(state: &Path, st: &Statement, now: u64) -> Result<Request> {
    let r = Request {
        id: st.id(),
        text: st.text(),
        statement: st.clone(),
        created: now,
    };
    write_atomic(&dir(state).join(format!("{}.request.json", r.id)), &r)?;
    Ok(r)
}

/// The request `id`, if there is one and its text is the text of its own statement.
pub fn read_request(state: &Path, id: &str) -> Option<Request> {
    if !valid_id(id) {
        return None;
    }
    let r: Request = serde_json::from_str(
        &std::fs::read_to_string(dir(state).join(format!("{id}.request.json"))).ok()?,
    )
    .ok()?;
    let s = &r.statement;
    let st = Statement::new(&s.repo, s.pr, &s.head, &s.method, &s.base, s.bypass).ok()?;
    (st.id() == id && st.text() == r.text).then_some(r)
}

fn proof_path(state: &Path, id: &str) -> PathBuf {
    dir(state).join(format!("{id}.passkey.json"))
}

pub fn write_proof(state: &Path, id: &str, p: &PasskeyProof) -> Result<()> {
    ensure!(valid_id(id), "bad request id");
    write_atomic(&proof_path(state, id), p)
}

pub fn read_proof(state: &Path, id: &str) -> Option<PasskeyProof> {
    serde_json::from_str(&std::fs::read_to_string(proof_path(state, id)).ok()?).ok()
}

/// A refused stored signature is set aside, for whoever wants to see why.
fn retire_proof(state: &Path, id: &str, as_what: &str) {
    let p = proof_path(state, id);
    let _ = std::fs::rename(&p, p.with_extension(format!("{as_what}.json")));
}

fn used_dir(state: &Path) -> PathBuf {
    dir(state).join("used")
}

/// The name a passkey signature goes by among the used ones: the challenge it signed, which is
/// the statement and its time. Not the signature's own bytes: an ECDSA signature has a second
/// form (`s` replaced by `n - s`) that verifies as well and would go by another name.
fn used_name(text: &str, p: &PasskeyProof) -> String {
    hex(&challenge(text, p.iat))
}

/// Take a verified passkey signature over `text` for one landing: refuse it if it was taken
/// before, else mark it taken (written and flushed before the landing goes on) and remove the
/// stored file. Putting the file back, or keeping a copy, does not make it usable again.
///
/// The mark is one file per signature, created so that creating it twice fails: of two runs at
/// the same moment one takes it and the other is refused, with no lock, and anything that keeps
/// the mark from being written (an unreadable or unwritable directory) is a refusal too.
///
/// The marks are the user's files, as the rest of cake's state is: a process running as the same
/// user can delete one. What it cannot do is make a signature older than [`PROOF_MAX_AGE`] count,
/// or one for another repository, pull request, base or head.
fn take_once(state: &Path, id: &str, text: &str, p: &PasskeyProof) -> Result<()> {
    let used = used_dir(state);
    std::fs::create_dir_all(&used).context("cannot record that a passkey signature is used")?;
    let mut f = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(used.join(used_name(text, p)))
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            bail!("this passkey signature was already used for a landing")
        }
        Err(e) => {
            return Err(e).context("cannot record that a passkey signature is used");
        }
    };
    writeln!(f, "{id} {}", now())?;
    f.sync_all()?;
    let _ = std::fs::remove_file(proof_path(state, id));
    Ok(())
}

// ---- The one step `cake land` takes ----------------------------------------------------------

/// Whether this build accepts a passkey signature at all. A compile-time fact (the `passkey`
/// feature, off in the packaged binary): no flag, environment variable or file changes it.
pub const PASSKEY: bool = cfg!(feature = "passkey");

/// Why a build without the `passkey` feature refuses anything but Touch ID.
pub const TOUCH_ID_ONLY: &str =
    "this cake signs a landing with Touch ID only, on Bobby's Mac (it is built without the passkey path)";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Touch ID here; if it is cancelled or there is none, the passkey link
    Auto,
    TouchId,
    Passkey,
}

impl Mode {
    pub fn parse(s: &str) -> Result<Mode> {
        Ok(match s {
            "" | "auto" => Mode::Auto,
            "touch-id" => Mode::TouchId,
            "passkey" => Mode::Passkey,
            _ => bail!("--sign takes auto, touch-id or passkey, not `{s}`"),
        })
    }
}

/// Obtain and verify Bobby's signature over `st`, or fail with nothing sent.
///
/// 1. A stored passkey signature for this exact statement is verified and used (once).
/// 2. Otherwise Touch ID, unless `mode` is `Passkey`.
/// 3. If Touch ID is cancelled or not available here: write the request, print ONE https link,
///    and wait up to `wait` seconds for the sign page to store a passkey signature. With `wait`
///    0 it stops after printing the link.
///
/// In a build without the `passkey` feature (the packaged one) only step 2 exists: a stored
/// passkey signature is not read, however valid, `Mode::Passkey` is refused, and a cancelled or
/// unavailable Touch ID fails with nothing written and no link.
///
/// `say` gets the lines a person should read (the text to sign, the link).
pub fn obtain(
    st: &Statement,
    state: &Path,
    cfg: &Config,
    root: &str,
    mode: Mode,
    wait: u64,
    say: &mut dyn Write,
) -> Result<Proof> {
    let (text, id) = (st.text(), st.id());
    writeln!(say, "cake asks Bobby to sign exactly this: {text}")?;
    if !PASSKEY && mode == Mode::Passkey {
        bail!("not signed: {TOUCH_ID_ONLY}; nothing was sent");
    }
    let stored = |say: &mut dyn Write| -> Result<Option<Proof>> {
        if !PASSKEY {
            return Ok(None);
        }
        let Some(p) = read_proof(state, &id) else {
            return Ok(None);
        };
        match cfg
            .passkeys(root)
            .and_then(|pk| verify_passkey(&pk, &text, &p, now(), PROOF_MAX_AGE))
            .and_then(|proof| take_once(state, &id, &text, &p).map(|()| proof))
        {
            Ok(proof) => {
                writeln!(say, "signed by passkey ({})", proof.reference)?;
                if let Some(n) = &proof.notice {
                    writeln!(say, "{n}")?;
                }
                Ok(Some(proof))
            }
            Err(e) => {
                retire_proof(state, &id, "refused");
                Err(e.context(format!(
                    "the stored passkey signature for `{text}` is refused; nothing was sent"
                )))
            }
        }
    };
    // A landing that bypasses branch rules is signed with Touch ID at the machine and nothing
    // else: a stored passkey signature for it is not read, and no passkey link is offered.
    const BYPASS: &str =
        "a landing that bypasses branch rules is signed with Touch ID only, never a passkey";
    if st.bypass {
        ensure!(mode != Mode::Passkey, "not signed: {BYPASS}; nothing was sent");
        if PASSKEY && read_proof(state, &id).is_some() {
            retire_proof(state, &id, "refused");
            writeln!(say, "a stored passkey signature for this was set aside: {BYPASS}.")?;
        }
    } else if let Some(p) = stored(say)? {
        return Ok(p);
    }
    let mut why = String::new();
    if mode != Mode::Passkey {
        match &cfg.signer {
            None => why = "no Touch ID signer on this machine".into(),
            Some(s) => match touch_id(s, root, &text)? {
                Touch::Signed(p) => {
                    writeln!(say, "signed with Touch ID ({})", p.reference)?;
                    return Ok(p);
                }
                Touch::Cancelled(e) => why = format!("Touch ID was not completed ({e})"),
                Touch::Unavailable(e) => why = format!("Touch ID is not available ({e})"),
            },
        }
        if mode == Mode::TouchId {
            bail!("not signed: {why}; nothing was sent");
        }
        if !PASSKEY {
            bail!("not signed: {why}; {TOUCH_ID_ONLY}; nothing was sent");
        }
        if st.bypass {
            bail!("not signed: {why}; {BYPASS}; nothing was sent");
        }
    }
    // Say now, before a link is printed, when no passkey could approve: a link that leads to a
    // signature cake would refuse wastes Bobby's attention.
    if let Err(e) = cfg.passkeys(root) {
        bail!(
            "not signed: {}{e:#}; nothing was sent",
            if why.is_empty() { String::new() } else { format!("{why}; ") }
        );
    }
    let Some(url) = &cfg.url else {
        bail!("not signed: {why}; no passkey sign page is configured here; nothing was sent");
    };
    write_request(state, st, now())?;
    if !why.is_empty() {
        writeln!(say, "{why}.")?;
    }
    writeln!(say, "Sign with a passkey: {url}/{id}")?;
    if wait == 0 {
        bail!("not signed yet: the request is prepared and the link is above; nothing was sent");
    }
    writeln!(say, "waiting up to {wait} s for the signature")?;
    let until = now() + wait;
    loop {
        if let Some(p) = stored(say)? {
            return Ok(p);
        }
        if now() >= until {
            bail!(
                "not signed within {wait} s; nothing was sent. The link stays good: sign, then run this again"
            );
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}

// ---- Test keys -------------------------------------------------------------------------------

/// Software P-256 keys standing in for the Secure Enclave and for a passkey. Compiled only into
/// tests and `test-signers` builds.
#[cfg(any(test, feature = "test-signers"))]
pub mod testkey {
    use super::*;
    use p256::ecdsa::SigningKey;
    use p256::ecdsa::signature::Signer;

    fn key(secret: &[u8; 32]) -> SigningKey {
        SigningKey::from_slice(secret).expect("a P-256 scalar")
    }

    pub fn spki(secret: &[u8; 32]) -> String {
        // the fixed SPKI header of an uncompressed P-256 point, then the point
        let mut der = vec![
            0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06,
            0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
        ];
        der.extend_from_slice(key(secret).verifying_key().to_encoded_point(false).as_bytes());
        B64.encode(der)
    }

    pub fn sign_der(secret: &[u8; 32], bytes: &[u8]) -> Vec<u8> {
        let s: Signature = key(secret).sign(bytes);
        s.to_der().as_bytes().to_vec()
    }

    /// What `chitin-se sign` prints: base64 DER.
    pub fn sign(secret: &[u8; 32], bytes: &[u8]) -> String {
        B64.encode(sign_der(secret, bytes))
    }

    fn cose(secret: &[u8; 32]) -> Vec<u8> {
        let p = key(secret).verifying_key().to_encoded_point(false);
        let mut c = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20];
        c.extend_from_slice(p.x().expect("x"));
        c.extend_from_slice(&[0x22, 0x58, 0x20]);
        c.extend_from_slice(p.y().expect("y"));
        c
    }

    /// A passkey `pass` registered as `id` and endorsed by `root`.
    pub fn credential(root: &[u8; 32], pass: &[u8; 32], rp: &Rp, id: &str) -> Credential {
        labelled(root, pass, rp, id, "test phone")
    }

    /// A passkey `pass` registered as `id` under `label` and endorsed by `root`.
    pub fn labelled(root: &[u8; 32], pass: &[u8; 32], rp: &Rp, id: &str, label: &str) -> Credential {
        let mut c = Credential {
            id: id.into(),
            cose: B64U.encode(cose(pass)),
            label: label.into(),
            added: "2026-12-08T00:00:00.000Z".into(),
            nonce: "00112233445566778899aabbccddeeff".into(),
            endorsement: String::new(),
        };
        c.endorsement = sign(root, endorsement_input(rp, &c).as_bytes());
        c
    }

    /// A grant for `creds` signed by `root`, from `issued` for `days` days.
    pub fn grant(root: &[u8; 32], rp: &Rp, creds: &[Credential], issued: u64, days: u64) -> Grant {
        resign(
            root,
            Grant {
                issued,
                expires: issued + days * 86_400,
                rp_id: rp.rp_id.clone(),
                passkeys: creds.iter().map(Granted::of).collect(),
                note: "No earlier grant counts.".into(),
                nonce: "0123456789abcdef0123456789abcdef".into(),
                sig: String::new(),
            },
        )
    }

    /// `g` as it is now, signed by `root`.
    pub fn resign(root: &[u8; 32], mut g: Grant) -> Grant {
        if g.nonce.is_empty() {
            g.nonce = "0123456789abcdef0123456789abcdef".into();
        }
        let (bytes, _) = se_input_to(GRANT_RECIPIENT, &g.text(), &g.nonce);
        g.sig = sign(root, bytes.as_bytes());
        g
    }

    /// What an authenticator holding `pass` answers for `challenge` on `rp`, with these flags.
    pub fn assertion(pass: &[u8; 32], rp: &Rp, id: &str, challenge: &[u8], flags: u8) -> Assertion {
        let mut ad = sha256(rp.rp_id.as_bytes()).to_vec();
        ad.push(flags);
        ad.extend_from_slice(&[0, 0, 0, 0]);
        let cd = serde_json::to_vec(&json!({
            "type": "webauthn.get",
            "challenge": B64U.encode(challenge),
            "origin": rp.origin,
            "crossOrigin": false,
        }))
        .expect("json");
        let mut signed = ad.clone();
        signed.extend_from_slice(&sha256(&cd));
        Assertion {
            id: id.into(),
            ad: B64U.encode(&ad),
            cd: B64U.encode(&cd),
            s: B64U.encode(sign_der(pass, &signed)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: [u8; 32] = [7; 32];
    const AGENT: [u8; 32] = [9; 32];
    const PASS: [u8; 32] = [11; 32];
    const HEAD: &str = "74690c01725c883ac694a767833d33aa53f230d4";
    const OTHER: &str = "0000000000000000000000000000000000000001";
    const N: &str = "000102030405060708090a0b0c0d0e0f";

    fn st(repo: &str, pr: u64, head: &str) -> Statement {
        Statement::new(repo, pr, head, "squash", "main", false).unwrap()
    }

    fn rp() -> Rp {
        Rp::of_origin("https://sign.example.test").unwrap()
    }

    #[test]
    fn the_text_names_repo_pr_head_and_method() {
        let s = st("Empathic/Toolpath", 360, HEAD);
        assert_eq!(
            s.text(),
            format!("cake land: squash-merge empathic/toolpath#360 into main at head {HEAD}")
        );
        assert!(s.text().chars().count() <= 300, "Touch ID shows it whole");
        assert!(valid_id(&s.id()));
        let new = |repo, pr, head, method, base| Statement::new(repo, pr, head, method, base, false);
        assert!(new("empathic/tool path", 1, HEAD, "squash", "main").is_err());
        assert!(new("empathic/x\ny", 1, HEAD, "squash", "main").is_err());
        assert!(new("empathic/x", 1, &HEAD[..12], "squash", "main").is_err());
        assert!(new("empathic/x", 0, HEAD, "squash", "main").is_err());
        assert!(new("empathic/x", 1, HEAD, "force", "main").is_err());
        for base in ["", "main at head x", "a..b", "/main", "main\n"] {
            assert!(new("empathic/x", 1, HEAD, "squash", base).is_err(), "{base:?}");
        }
    }

    #[test]
    fn a_repository_is_owner_name_and_nothing_else() {
        assert_eq!(repo_name("Empathic/Tool.path_x-1").unwrap(), "empathic/tool.path_x-1");
        for bad in [
            "empathic", "empathic/", "/toolpath", "empathic/a/b", "empathic/..", "empathic/.",
            "empathic%2Ftoolpath", "empathic/tool%2e", "emp athic/x", "-empathic/x", "empathic-/x",
            "emp.athic/x", "empathic/x?y", "empathic/x#y", " empathic/x", "empathic/x ",
        ] {
            assert!(repo_name(bad).is_err(), "{bad:?}");
        }
    }

    /// The base branch and a bypass of the branch's rules are in the signed words: a signature
    /// over a plain merge into main is not one for another base, nor for a bypassing merge.
    #[test]
    fn a_signature_does_not_carry_to_another_base_or_to_a_bypass() {
        let plain = st("empathic/toolpath", 360, HEAD);
        let other = Statement::new("empathic/toolpath", 360, HEAD, "squash", "release", false).unwrap();
        let bypass = Statement::new("empathic/toolpath", 360, HEAD, "squash", "main", true).unwrap();
        assert!(bypass.text().ends_with(", bypassing branch rules"), "{}", bypass.text());
        assert!(other.text().contains(" into release at head "));
        let root = testkey::spki(&ROOT);
        let sig = testkey::sign(&ROOT, se_input(&plain.text(), N).0.as_bytes());
        assert!(verify_touch_id(&root, &plain.text(), N, &sig).is_ok());
        let proof = pass_proof(&plain.text(), 1000, 5);
        for s in [&other, &bypass] {
            assert_ne!(s.id(), plain.id());
            assert!(verify_touch_id(&root, &s.text(), N, &sig).is_err(), "{s:?}");
            assert!(verify_passkey(&keys(), &s.text(), &proof, 1010, 60).is_err(), "{s:?}");
        }
    }

    /// After the signature, GitHub is asked again; anything that moved refuses the landing.
    #[test]
    fn a_pull_request_that_is_no_longer_what_was_signed_does_not_match() {
        let s = st("empathic/toolpath", 360, HEAD);
        let pr = || {
            json!({ "number": 360, "state": "open", "head": { "sha": HEAD },
                "base": { "ref": "main", "repo": { "full_name": "Empathic/Toolpath" } } })
        };
        s.matches(&pr()).unwrap();
        let moved = |f: &dyn Fn(&mut Value)| {
            let mut p = pr();
            f(&mut p);
            s.matches(&p).unwrap_err().to_string()
        };
        assert!(moved(&|p| p["base"]["ref"] = "release".into()).contains("base"));
        assert!(moved(&|p| p["head"]["sha"] = OTHER.into()).contains("head"));
        assert!(moved(&|p| p["state"] = "closed".into()).contains("not open"));
        assert!(moved(&|p| p["number"] = 361.into()).contains("#360"));
        assert!(moved(&|p| p["base"]["repo"]["full_name"] = "empathic/clax".into()).contains("repository"));
        assert!(moved(&|p| p["base"]["repo"] = Value::Null).contains("repository"));
        assert!(s.matches(&Value::Null).is_err());
    }

    /// A passkey signature is taken once. Putting the file back does not make it count again.
    #[test]
    fn a_passkey_signature_put_back_after_use_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let s = st("empathic/toolpath", 360, HEAD);
        let p = pass_proof(&s.text(), now(), 5);
        write_proof(d.path(), &s.id(), &p).unwrap();
        take_once(d.path(), &s.id(), &s.text(), &p).unwrap();
        assert!(read_proof(d.path(), &s.id()).is_none(), "the stored file is gone");
        write_proof(d.path(), &s.id(), &p).unwrap();
        let e = take_once(d.path(), &s.id(), &s.text(), &p).unwrap_err();
        assert!(e.to_string().contains("already used"), "{e}");
        // a later signature over the same statement is another one, and is not used yet
        take_once(d.path(), &s.id(), &s.text(), &pass_proof(&s.text(), now() + 1, 5)).unwrap();
        // and `land` holds a signature to the page's five minutes
        assert_eq!(PROOF_MAX_AGE, CHALLENGE_MAX_AGE);
        assert_eq!(PROOF_MAX_AGE, 300);
    }

    /// An ECDSA signature (r, s) has a twin, (r, n - s), over the same bytes. Whether or not the
    /// verifier accepts the twin, it is the same signature to the used marks: one tap, one use.
    #[test]
    fn the_other_form_of_a_used_signature_is_used_too() {
        let d = tempfile::tempdir().unwrap();
        let s = st("empathic/toolpath", 360, HEAD);
        let p = pass_proof(&s.text(), now(), 5);
        let sig = Signature::from_der(&B64U.decode(&p.assertion.s).unwrap()).unwrap();
        let (r, neg) = (sig.r(), -*sig.s());
        let twin = Signature::from_scalars(r.to_bytes(), neg.to_bytes()).unwrap();
        let mut q = p.clone();
        q.assertion.s = B64U.encode(twin.to_der().as_bytes());
        assert_ne!(q.assertion.s, p.assertion.s);
        let rp = rp();
        let c = [testkey::credential(&ROOT, &PASS, &rp, "cred-1")];
        let g = testkey::grant(&ROOT, &rp, &c, now() - 10, 90);
        let pk = granted(&testkey::spki(&ROOT), &rp, &c, Some(&g), now(), 1).unwrap();
        // why the marks are named for what was signed: p256 takes both forms, so marks named
        // for the signature's bytes would let one tap land twice
        assert!(
            verify_passkey(&pk, &s.text(), &q, now(), PROOF_MAX_AGE).is_ok(),
            "p256 no longer verifies the n - s form of a signature. Nothing is less safe for that: the used marks do not depend on it. Drop this assertion and keep the rest"
        );
        take_once(d.path(), &s.id(), &s.text(), &p).unwrap();
        let e = take_once(d.path(), &s.id(), &s.text(), &q).unwrap_err();
        assert!(e.to_string().contains("already used"), "{e}");
    }

    /// If the used marks cannot be read or written, nothing is taken: only "no such mark" means
    /// unused.
    #[test]
    fn a_used_record_that_cannot_be_written_refuses() {
        let d = tempfile::tempdir().unwrap();
        let s = st("empathic/toolpath", 360, HEAD);
        let p = pass_proof(&s.text(), now(), 5);
        // where the marks' directory should be, a plain file
        std::fs::create_dir_all(dir(d.path())).unwrap();
        std::fs::write(used_dir(d.path()), b"").unwrap();
        write_proof(d.path(), &s.id(), &p).unwrap();
        let e = take_once(d.path(), &s.id(), &s.text(), &p).unwrap_err();
        assert!(e.to_string().contains("cannot record"), "{e}");
        assert!(read_proof(d.path(), &s.id()).is_some(), "not taken");
        // and a mark that exists but cannot be read is still a mark
        std::fs::remove_file(used_dir(d.path())).unwrap();
        std::fs::create_dir_all(used_dir(d.path()).join(used_name(&s.text(), &p))).unwrap();
        let e = take_once(d.path(), &s.id(), &s.text(), &p).unwrap_err();
        assert!(e.to_string().contains("already used"), "{e}");
    }

    #[test]
    fn the_compiled_root_is_a_p256_key_and_no_env_replaces_it_without_the_feature() {
        let der = B64.decode(BOBBY_SPKI).unwrap();
        VerifyingKey::from_public_key_der(&der).unwrap();
        if !cfg!(feature = "test-signers") {
            assert_eq!(root_spki(), BOBBY_SPKI);
        }
    }

    #[test]
    fn touch_id_over_the_same_text_verifies() {
        let text = st("empathic/toolpath", 360, HEAD).text();
        let sig = testkey::sign(&ROOT, se_input(&text, N).0.as_bytes());
        let p = verify_touch_id(&testkey::spki(&ROOT), &text, N, &sig).unwrap();
        assert_eq!((p.by.as_str(), p.text.as_str()), ("touch-id", text.as_str()));
        assert!(p.reference.starts_with("touch-id:"));
    }

    #[test]
    fn touch_id_over_another_head_repo_or_pr_is_refused() {
        let signed = st("empathic/toolpath", 360, HEAD).text();
        let sig = testkey::sign(&ROOT, se_input(&signed, N).0.as_bytes());
        let root = testkey::spki(&ROOT);
        for other in [
            st("empathic/toolpath", 360, OTHER),
            st("empathic/clax", 360, HEAD),
            st("empathic/toolpath", 361, HEAD),
            Statement::new("empathic/toolpath", 360, HEAD, "merge", "main", false).unwrap(),
        ] {
            assert!(verify_touch_id(&root, &other.text(), N, &sig).is_err(), "{other:?}");
        }
        // and not under another nonce
        assert!(verify_touch_id(&root, &signed, "ffffffffffffffffffffffffffffffff", &sig).is_err());
    }

    #[test]
    fn a_signature_by_any_other_key_or_none_is_refused() {
        let text = st("empathic/toolpath", 360, HEAD).text();
        let root = testkey::spki(&ROOT);
        let agent = testkey::sign(&AGENT, se_input(&text, N).0.as_bytes());
        assert!(verify_touch_id(&root, &text, N, &agent).is_err());
        assert!(verify_touch_id(&root, &text, N, "").is_err());
        assert!(verify_touch_id(&root, &text, N, "yes").is_err());
        // the real root refuses the test key too
        let test = testkey::sign(&ROOT, se_input(&text, N).0.as_bytes());
        assert!(verify_touch_id(BOBBY_SPKI, &text, N, &test).is_err());
    }

    fn keys() -> Passkeys {
        let c = [testkey::credential(&ROOT, &PASS, &rp(), "cred-1")];
        let g = testkey::grant(&ROOT, &rp(), &c, 1000, 90);
        granted(&testkey::spki(&ROOT), &rp(), &c, Some(&g), 2000, 1).unwrap()
    }

    fn pass_proof(text: &str, iat: u64, flags: u8) -> PasskeyProof {
        PasskeyProof {
            iat,
            assertion: testkey::assertion(&PASS, &rp(), "cred-1", &challenge(text, iat), flags),
        }
    }

    #[test]
    fn a_passkey_assertion_over_the_same_text_verifies() {
        let text = st("empathic/toolpath", 360, HEAD).text();
        let p = verify_passkey(&keys(), &text, &pass_proof(&text, 1000, 5), 1010, 60).unwrap();
        assert_eq!(p.by, "passkey");
    }

    #[test]
    fn a_passkey_assertion_over_another_head_repo_or_pr_is_refused() {
        let signed = st("empathic/toolpath", 360, HEAD).text();
        let proof = pass_proof(&signed, 1000, 5);
        for other in [
            st("empathic/toolpath", 360, OTHER),
            st("empathic/clax", 360, HEAD),
            st("empathic/toolpath", 361, HEAD),
        ] {
            let e = verify_passkey(&keys(), &other.text(), &proof, 1010, 60).unwrap_err();
            assert!(e.to_string().contains("different challenge"), "{e}");
        }
    }

    #[test]
    fn a_passkey_needs_presence_verification_freshness_and_this_origin() {
        let text = st("empathic/toolpath", 360, HEAD).text();
        let k = keys();
        // user present but not verified; neither
        assert!(verify_passkey(&k, &text, &pass_proof(&text, 1000, 1), 1010, 60).is_err());
        assert!(verify_passkey(&k, &text, &pass_proof(&text, 1000, 0), 1010, 60).is_err());
        // too old; from the future; another issue time than the one signed
        assert!(verify_passkey(&k, &text, &pass_proof(&text, 1000, 5), 2000, 60).is_err());
        assert!(verify_passkey(&k, &text, &pass_proof(&text, 5000, 5), 1010, 60).is_err());
        let mut moved = pass_proof(&text, 1000, 5);
        moved.iat = 1005;
        assert!(verify_passkey(&k, &text, &moved, 1010, 60).is_err());
        // made for another site
        let elsewhere = Rp::of_origin("https://evil.example.test").unwrap();
        let a = testkey::assertion(&PASS, &elsewhere, "cred-1", &challenge(&text, 1000), 5);
        assert!(verify_assertion(&k, &challenge(&text, 1000), &a).is_err());
        // a chitin challenge for the same words is not a cake challenge
        let chitin = sha256(format!("chitin-webauthn.v1\n{text}\n1000").as_bytes());
        let a = testkey::assertion(&PASS, &rp(), "cred-1", &chitin, 5);
        assert!(verify_assertion(&k, &challenge(&text, 1000), &a).is_err());
    }

    #[test]
    fn a_passkey_the_root_did_not_endorse_counts_for_nothing() {
        let text = st("empathic/toolpath", 360, HEAD).text();
        let root = testkey::spki(&ROOT);
        // an agent writes its own credential into the file, endorsed by its own key
        let own = testkey::credential(&AGENT, &AGENT, &rp(), "cred-agent");
        let pk = passkeys(&root, &rp(), &[own]);
        assert!(pk.keys.is_empty());
        let a = testkey::assertion(&AGENT, &rp(), "cred-agent", &challenge(&text, 1000), 5);
        let e = verify_assertion(&pk, &challenge(&text, 1000), &a).unwrap_err();
        assert!(e.to_string().contains("unknown passkey"), "{e}");
        // an endorsed credential whose key was swapped afterwards
        let mut swapped = testkey::credential(&ROOT, &PASS, &rp(), "cred-1");
        swapped.cose = testkey::credential(&ROOT, &AGENT, &rp(), "cred-1").cose;
        assert!(passkeys(&root, &rp(), &[swapped]).keys.is_empty());
        // an endorsement for another relying party
        let c = testkey::credential(&ROOT, &PASS, &Rp::of_origin("https://other.example.test").unwrap(), "cred-1");
        assert!(passkeys(&root, &rp(), &[c]).keys.is_empty());
    }

    /// On Bobby's Mac only (`cargo test -p cake-sign -- --ignored`): the passkeys chitin
    /// registered verify under the compiled root with this crate's byte formats.
    #[test]
    #[ignore]
    fn this_machines_registered_passkeys_are_endorsed_by_the_compiled_root() {
        let c = Config::load();
        let pk = c.passkeys(BOBBY_SPKI).unwrap();
        println!("signer: {:?}; sign page: {:?}; endorsed passkeys: {}", c.signer, c.url, pk.keys.len());
        assert!(!pk.keys.is_empty());
    }

    fn cfg(dir: &Path, signer: Option<&Path>) -> Config {
        let creds = dir.join("creds.json");
        let c = testkey::credential(&ROOT, &PASS, &rp(), "cred-1");
        let grant = dir.join("grant.json");
        write_grant(&grant, &testkey::grant(&ROOT, &rp(), std::slice::from_ref(&c), now() - 10, 90)).unwrap();
        std::fs::write(&creds, serde_json::to_vec(&json!({ "credentials": [c] })).unwrap()).unwrap();
        Config {
            signer: signer.map(|p| p.to_string_lossy().to_string()),
            rp: Some(rp()),
            credentials: creds,
            url: Some("https://sign.example.test/cake-sign".into()),
            grant,
        }
    }

    /// Names GitHub allows can make a landing's text longer than the prompt shows. It is refused
    /// before the signer starts; one character less still reaches the signer.
    #[test]
    fn a_landing_text_the_prompt_cannot_show_whole_is_refused_before_the_signer() {
        let d = tempfile::tempdir().unwrap();
        let (signer, root) = (d.path().join("no-such-signer"), testkey::spki(&ROOT));
        let at = |n: usize| touch_id(signer.to_str().unwrap(), &root, &"x".repeat(n));
        // 300 gets as far as starting the signer, which is not there
        assert!(matches!(at(GRANT_TEXT_MAX), Ok(Touch::Unavailable(_))));
        let e = at(GRANT_TEXT_MAX + 1).err().unwrap().to_string();
        assert!(e.contains("301 characters") && e.contains("nothing was asked"), "{e}");

        let repo = format!("{}/{}", "o".repeat(39), "r".repeat(100));
        let s = Statement::new(&repo, 1, HEAD, "squash", &"b".repeat(100), false).unwrap();
        assert!(s.text().chars().count() > GRANT_TEXT_MAX);
        let c = cfg(d.path(), Some(&signer));
        for mode in [Mode::Auto, Mode::TouchId] {
            let e = obtain(&s, d.path(), &c, &root, mode, 0, &mut Vec::new()).unwrap_err().to_string();
            assert!(e.contains("nothing was asked"), "{mode:?}: {e}");
        }
    }

    /// The packaged shape: a passkey signature that is Bobby's, fresh, under a grant and for
    /// exactly this statement lands nothing and is not consumed, and no link or request is
    /// written, whatever the mode.
    #[cfg(not(feature = "passkey"))]
    #[test]
    fn without_the_passkey_feature_a_valid_passkey_signature_counts_for_nothing() {
        let d = tempfile::tempdir().unwrap();
        let (s, c, root) = (st("empathic/toolpath", 360, HEAD), cfg(d.path(), None), testkey::spki(&ROOT));
        let proof = pass_proof(&s.text(), now(), 5);
        // it is valid: the checks `obtain` runs with the feature on accept it
        verify_passkey(&c.passkeys(&root).unwrap(), &s.text(), &proof, now(), PROOF_MAX_AGE).unwrap();
        write_proof(d.path(), &s.id(), &proof).unwrap();
        for mode in [Mode::Auto, Mode::TouchId, Mode::Passkey] {
            let mut out = Vec::new();
            let e = obtain(&s, d.path(), &c, &root, mode, 900, &mut out).unwrap_err().to_string();
            let out = String::from_utf8(out).unwrap();
            assert!(e.contains("not signed") && e.contains("nothing was sent"), "{mode:?}: {e}");
            assert!(!out.contains("https://"), "{mode:?}: {out}");
        }
        assert!(read_proof(d.path(), &s.id()).is_some());
        assert!(read_request(d.path(), &s.id()).is_none());
    }

    #[cfg(feature = "passkey")]
    #[test]
    fn with_no_signature_obtain_prints_one_link_and_sends_nothing() {
        let d = tempfile::tempdir().unwrap();
        let s = st("empathic/toolpath", 360, HEAD);
        let mut out = Vec::new();
        let e = obtain(&s, d.path(), &cfg(d.path(), None), &testkey::spki(&ROOT), Mode::Auto, 0, &mut out)
            .unwrap_err();
        assert!(e.to_string().contains("not signed yet"), "{e}");
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains(&s.text()), "{out}");
        assert_eq!(out.matches("https://").count(), 1, "{out}");
        assert!(out.contains(&format!("https://sign.example.test/cake-sign/{}", s.id())), "{out}");
        assert_eq!(read_request(d.path(), &s.id()).unwrap().text, s.text());
    }

    #[cfg(feature = "passkey")]
    #[test]
    fn a_stored_passkey_signature_is_used_once_and_only_for_its_own_statement() {
        let d = tempfile::tempdir().unwrap();
        let (s, c, root) = (st("empathic/toolpath", 360, HEAD), cfg(d.path(), None), testkey::spki(&ROOT));
        write_proof(d.path(), &s.id(), &pass_proof(&s.text(), now(), 5)).unwrap();
        let p = obtain(&s, d.path(), &c, &root, Mode::Auto, 0, &mut Vec::new()).unwrap();
        assert_eq!(p.by, "passkey");
        // used: a second landing needs a second signature
        assert!(obtain(&s, d.path(), &c, &root, Mode::Auto, 0, &mut Vec::new()).is_err());
        // a signature for another head filed under this statement's id is refused, and set aside
        let other = st("empathic/toolpath", 360, OTHER);
        write_proof(d.path(), &s.id(), &pass_proof(&other.text(), now(), 5)).unwrap();
        let e = obtain(&s, d.path(), &c, &root, Mode::Auto, 0, &mut Vec::new()).unwrap_err();
        assert!(format!("{e:#}").contains("refused"), "{e:#}");
        assert!(read_proof(d.path(), &s.id()).is_none());
        // a file an agent wrote without any passkey
        std::fs::write(proof_path(d.path(), &s.id()), br#"{"iat":1,"assertion":{"id":"cred-1","ad":"","cd":"","s":""}}"#).unwrap();
        assert!(obtain(&s, d.path(), &c, &root, Mode::Auto, 0, &mut Vec::new()).is_err());
    }

    #[test]
    fn a_date_is_the_utc_day() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(951_782_400), "2000-02-29");
        assert_eq!(date(1_796_774_399), "2026-12-08");
        assert_eq!(date(1_796_774_400), "2026-12-09");
        assert_eq!(stamp(1_796_774_399), "2026-12-08 23:59:59");
        assert_eq!(stamp(1_796_774_400 + 14 * 3600 + 3 * 60 + 7), "2026-12-09 14:03:07");
        assert_eq!(stamp(GRANT_NOT_BEFORE), "2026-12-09 00:00:00");
    }

    fn ids(cs: &[Credential]) -> Vec<&str> {
        cs.iter().map(|c| c.id.as_str()).collect()
    }

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_grant_text_says_how_many_who_what_and_from_when_until_when_in_utc() {
        let c = [testkey::credential(&ROOT, &PASS, &rp(), "cred-1")];
        let g = testkey::grant(&ROOT, &rp(), &c, 1_796_774_400, 90);
        let h = Granted::of(&c[0]).hash();
        assert_eq!(h.len(), 8);
        let t = g.text();
        assert!(
            t.starts_with(&format!("cake: 1 passkey may approve landing pull requests, never one bypassing branch rules: test phone #{h}. From now, 2026-12-09 00:00:00, to 2027-03-09 00:00:00 UTC. No earlier grant counts. (")),
            "{t}"
        );
        // the same label on another key or another id reads differently
        let other_key = testkey::credential(&ROOT, &AGENT, &rp(), "cred-1");
        let other_id = testkey::credential(&ROOT, &PASS, &rp(), "cred-2");
        assert_ne!(Granted::of(&other_key).hash(), h);
        assert_ne!(Granted::of(&other_id).hash(), h);
        // a label cannot put words into the prompt
        let odd = testkey::labelled(&ROOT, &PASS, &rp(), "cred-1", "phone\nmay bypass; ");
        let g = testkey::grant(&ROOT, &rp(), &[odd], 1000, 90);
        assert!(g.text().contains(": phone?ma..ypass? #"), "{}", g.text());
        assert!(!g.text().contains('\n'));
    }

    /// The signer shows 300 characters whole and hides the middle of more. Three passkeys with
    /// labels as long as cake shows fit; what does not fit is not asked and does not count.
    #[test]
    fn a_grant_whose_text_the_prompt_would_not_show_whole_is_refused() {
        let root = testkey::spki(&ROOT);
        let mk = |n: usize| -> Vec<Credential> {
            (0..n)
                .map(|i| testkey::labelled(&ROOT, &PASS, &rp(), &format!("cred-{i}"), &format!("M{i} Bobby's iPhone 17 Pro and more")))
                .collect()
        };
        let three = choose(5000, &mk(3), None, true, &[], &[]).unwrap();
        let g = propose_grant(&rp(), &three, 1_796_774_400, 90).unwrap();
        let n = g.text().chars().count();
        assert!(n <= GRANT_TEXT_MAX && n > GRANT_TEXT_MAX - 25, "{n}: {}", g.text());
        assert!(g.text().contains("M2 Bobby..d more #"), "{}", g.text());
        // and so does their renewal, whose note is the longest one that changes nothing: it
        // names the grant renewed, here an expired one
        let base = testkey::resign(&ROOT, g);
        let late = base.expires + 86_400;
        let renewal = choose(late, &mk(3), Some(&base), false, &[], &[]).unwrap();
        assert_eq!(renewal.note, "Same as expired grant of 2026-12-09 00:00.");
        let n = propose_grant(&rp(), &renewal, late, 90).unwrap().text().chars().count();
        assert!(n <= GRANT_TEXT_MAX && n > GRANT_TEXT_MAX - 10, "{n}");
        let four = choose(5000, &mk(4), None, true, &[], &[]).unwrap();
        let e = propose_grant(&rp(), &four, 1_796_774_400, 90).unwrap_err().to_string();
        assert!(e.contains("nothing was asked") && e.contains("shorter labels"), "{e}");
        // signed all the same (an agent called the signer itself): it does not count
        let long = testkey::grant(&ROOT, &rp(), &mk(4), 1000, 90);
        assert!(long.text().chars().count() > GRANT_TEXT_MAX);
        let e = long.verify(&root, &rp(), 2000, 1).unwrap_err().to_string();
        assert!(e.contains("shows at most 300 whole"), "{e}");
        // nor does a note that is not plain words
        let mut noted = testkey::grant(&ROOT, &rp(), &mk(1), 1000, 90);
        noted.note = "Same as the last grant.\u{202e}".into();
        assert!(testkey::resign(&ROOT, noted).verify(&root, &rp(), 2000, 1).is_err());
    }

    #[test]
    fn a_grant_counts_only_signed_by_the_root_unchanged_in_date_and_not_before_the_floor() {
        let root = testkey::spki(&ROOT);
        let c = [testkey::credential(&ROOT, &PASS, &rp(), "cred-1")];
        let g = testkey::grant(&ROOT, &rp(), &c, 1000, 90);
        let end = 1000 + 90 * 86_400;
        g.verify(&root, &rp(), 1000, 1).unwrap();
        g.verify(&root, &rp(), end - 1, 1000).unwrap();
        let no = |g: &Grant, now: u64, floor: u64| g.verify(&root, &rp(), now, floor).unwrap_err().to_string();
        assert!(no(&g, end, 1).contains("expired"));
        assert!(no(&g, 900, 1).contains("future"));
        assert!(no(&g, 2000, 1001).contains("revoked"));
        // anything changed after signing: a date, the list, a label, a key, the note
        let mut later = g.clone();
        later.expires += 86_400;
        assert!(later.verify(&root, &rp(), 2000, 1).is_err());
        let mut newer = g.clone();
        newer.issued += 500;
        assert!(newer.verify(&root, &rp(), 2000, 1).is_err());
        let longer = testkey::grant(&ROOT, &rp(), &c, 1000, 91);
        assert!(no(&longer, 2000, 1).contains("longer than 90 days"));
        let mut added = g.clone();
        added.passkeys.push(Granted { id: "cred-agent".into(), cose: c[0].cose.clone(), label: "agent".into() });
        assert!(added.verify(&root, &rp(), 2000, 1).is_err());
        let mut swapped = g.clone();
        swapped.passkeys[0].cose = testkey::credential(&ROOT, &AGENT, &rp(), "cred-1").cose;
        assert!(swapped.verify(&root, &rp(), 2000, 1).is_err());
        let mut relabelled = g.clone();
        relabelled.passkeys[0].label = "test phone ".into();
        assert!(relabelled.verify(&root, &rp(), 2000, 1).is_err());
        let mut noted = g.clone();
        noted.note = "Same as the last grant.".into();
        assert!(noted.verify(&root, &rp(), 2000, 1).is_err());
        // an agent's own grant; a grant for another sign page; a landing signature is not a grant
        assert!(testkey::grant(&AGENT, &rp(), &c, 1000, 90).verify(&root, &rp(), 2000, 1).is_err());
        let other = Rp::of_origin("https://other.example.test").unwrap();
        assert!(g.verify(&root, &other, 2000, 1).is_err());
        assert!(testkey::grant(&ROOT, &other, &c, 1000, 90).verify(&root, &rp(), 2000, 1).is_err());
        let mut landing = g.clone();
        landing.sig = testkey::sign(&ROOT, se_input(&g.text(), &g.nonce).0.as_bytes());
        assert!(landing.verify(&root, &rp(), 2000, 1).is_err());
        // one id twice
        let twice = testkey::grant(&ROOT, &rp(), &[c[0].clone(), testkey::labelled(&ROOT, &AGENT, &rp(), "cred-1", "tablet")], 1000, 90);
        assert!(no(&twice, 2000, 1).contains("twice"));
    }

    /// Revoking is raising the floor, and the floor is an issue time: it is in the text Bobby
    /// signed and it cannot be later than the clock. So a floor raised to the present is above
    /// every grant signed so far. Nothing is read from the grant file to decide it, so deleting
    /// the file, or keeping an older grant aside, changes nothing; and there is no number in a
    /// grant that could be made large to stay above every floor.
    #[test]
    fn raising_the_floor_ends_every_grant_signed_before_whatever_is_on_disk() {
        let root = testkey::spki(&ROOT);
        let c = [testkey::credential(&ROOT, &PASS, &rp(), "cred-1")];
        let now = 50_000_000;
        // the latest issue time that counts at `now` is now (with a minute for clocks)
        testkey::grant(&ROOT, &rp(), &c, now + 60, 90).verify(&root, &rp(), now, 1).unwrap();
        let ahead = testkey::grant(&ROOT, &rp(), &c, now + 61, 90);
        assert!(ahead.verify(&root, &rp(), now, 1).unwrap_err().to_string().contains("future"));
        // a release whose floor is past that: every grant that counted at `now` is revoked,
        // the oldest and the newest alike, with no grant file consulted
        let floor = now + 61;
        for issued in [now - 80 * 86_400, now - 1, now, now + 60] {
            let g = testkey::grant(&ROOT, &rp(), &c, issued, 90);
            g.verify(&root, &rp(), now, 1).unwrap();
            let e = g.verify(&root, &rp(), floor + 10, floor).unwrap_err().to_string();
            assert!(e.contains("revoked"), "{issued}: {e}");
            let e = granted(&root, &rp(), &c, Some(&g), floor + 10, floor).err().unwrap().to_string();
            assert!(e.contains("revoked") && e.contains("cake passkeys grant"), "{issued}: {e}");
            // moving its issue time up to the floor breaks Bobby's signature
            let mut moved = g.clone();
            moved.issued = floor;
            assert!(moved.verify(&root, &rp(), floor + 10, floor).unwrap_err().to_string().contains("not signed by Bobby's key"));
        }
        // What the raise does not end: a grant signed before it with a start still ahead. It is
        // refused until its start, and from then it counts, above the floor. cake proposes no
        // such grant (`propose_grant` starts at the time it is given, and the verb gives now);
        // one signed outside cake reads "From now, <a later time>" in the prompt.
        let post = testkey::grant(&ROOT, &rp(), &c, floor + 100 * 86_400, 90);
        assert!(post.verify(&root, &rp(), floor + 10, floor).unwrap_err().to_string().contains("future"));
        post.verify(&root, &rp(), floor + 100 * 86_400, floor).unwrap();
        assert!(post.text().contains(&format!(". From now, {}, to ", stamp(post.issued))));
        // the grant Bobby signs after the raise counts, with no earlier grant anywhere
        let fresh = testkey::grant(&ROOT, &rp(), &c, floor + 5, 90);
        assert_eq!(granted(&root, &rp(), &c, Some(&fresh), floor + 10, floor).unwrap().keys.len(), 1);
        // a grant carries no serial or counter: an old file with one reads as the same grant
        let old: Grant = serde_json::from_value(json!({
            "serial": u64::MAX, "issued": fresh.issued, "expires": fresh.expires, "rp_id": fresh.rp_id,
            "passkeys": fresh.passkeys, "note": fresh.note, "nonce": fresh.nonce, "sig": fresh.sig,
        }))
        .unwrap();
        assert_eq!(old.text(), fresh.text());
        assert!(!serde_json::to_string(&old).unwrap().contains("serial"));
    }

    #[test]
    fn a_passkey_counts_only_while_a_grant_names_it_with_its_own_key() {
        let root = testkey::spki(&ROOT);
        let one = testkey::credential(&ROOT, &PASS, &rp(), "cred-1");
        let two = testkey::labelled(&ROOT, &AGENT, &rp(), "cred-2", "tablet");
        let both = [one.clone(), two.clone()];
        // no grant: none
        let e = granted(&root, &rp(), &both, None, 2000, 1).err().unwrap().to_string();
        assert!(e.contains("no passkey grant") && e.contains("cake passkeys grant"), "{e}");
        // a grant for one: only that one
        let g = testkey::grant(&ROOT, &rp(), std::slice::from_ref(&one), 1000, 90);
        let pk = granted(&root, &rp(), &both, Some(&g), 2000, 1).unwrap();
        assert_eq!(pk.keys.iter().map(|(i, _)| i.as_str()).collect::<Vec<_>>(), ["cred-1"]);
        assert_eq!(pk.under.as_ref().unwrap().issued, 1000);
        // the granted id re-registered with another key (endorsed or not) does not count
        let mut rekeyed = testkey::credential(&ROOT, &AGENT, &rp(), "cred-1");
        assert!(granted(&root, &rp(), std::slice::from_ref(&rekeyed), Some(&g), 2000, 1).unwrap().keys.is_empty());
        rekeyed.endorsement = "x".into();
        assert!(granted(&root, &rp(), &[rekeyed], Some(&g), 2000, 1).unwrap().keys.is_empty());
        // the granted passkey in a file where its endorsement is gone does not count
        let mut bare = one.clone();
        bare.endorsement = "x".into();
        assert!(granted(&root, &rp(), &[bare], Some(&g), 2000, 1).unwrap().keys.is_empty());
        // a grant naming a passkey chitin's file does not hold counts for nothing
        assert!(granted(&root, &rp(), &[two], Some(&g), 2000, 1).unwrap().keys.is_empty());
        // expired, or before the floor: an error that says what renews it
        assert!(granted(&root, &rp(), &both, Some(&g), 1000 + 91 * 86_400, 1).is_err());
        assert!(granted(&root, &rp(), &both, Some(&g), 2000, 1001).is_err());
    }

    /// Two credentials registered under one id (a passkey registered again): the grant names
    /// one of them by its key, and that key alone is admitted, whichever comes first in the file.
    #[test]
    fn a_grant_admits_the_key_it_names_not_another_registered_under_the_same_id() {
        let root = testkey::spki(&ROOT);
        let other = testkey::credential(&ROOT, &AGENT, &rp(), "cred-1");
        let named = testkey::credential(&ROOT, &PASS, &rp(), "cred-1");
        let g = testkey::grant(&ROOT, &rp(), std::slice::from_ref(&named), 1000, 90);
        let text = st("empathic/toolpath", 360, HEAD).text();
        let by_other = PasskeyProof {
            iat: 2000,
            assertion: testkey::assertion(&AGENT, &rp(), "cred-1", &challenge(&text, 2000), 5),
        };
        for file in [[other.clone(), named.clone()], [named.clone(), other.clone()]] {
            let pk = granted(&root, &rp(), &file, Some(&g), 2000, 1).unwrap();
            assert_eq!(pk.keys.len(), 1);
            verify_passkey(&pk, &text, &pass_proof(&text, 2000, 5), 2010, 60).unwrap();
            let e = verify_passkey(&pk, &text, &by_other, 2010, 60).unwrap_err().to_string();
            assert!(e.contains("bad assertion signature"), "{e}");
        }
    }

    /// A routine renewal names the passkeys of the last grant and no other: one Bobby left out
    /// stays out though chitin still holds it, endorsed. It comes back only when asked for by
    /// name, and then the text he signs says so.
    #[test]
    fn renewing_names_the_last_grants_passkeys_and_a_dropped_one_stays_out() {
        let phone = testkey::labelled(&ROOT, &PASS, &rp(), "cred-1", "phone");
        let tablet = testkey::labelled(&ROOT, &PASS, &rp(), "cred-2", "tablet");
        let laptop = testkey::labelled(&ROOT, &AGENT, &rp(), "cred-3", "laptop");
        let reg = [phone.clone(), tablet.clone(), laptop.clone()];
        let name = |c: &Credential| Granted::of(c).name();
        let sign = |c: &Choice, at: u64| testkey::resign(&ROOT, propose_grant(&rp(), c, at, 90).unwrap());
        // with no grant to renew, the passkeys must be named
        let e = choose(5000, &reg, None, false, &[], &[]).unwrap_err().to_string();
        assert!(e.contains("nothing was asked") && e.contains("--all") && e.contains(&name(&laptop)), "{e}");
        // Bobby grants the phone and the tablet, not the laptop
        let first = choose(5000, &reg, None, false, &words(&["phone", "tablet"]), &[]).unwrap();
        assert_eq!(first.note, "No earlier grant counts.");
        let g1 = sign(&first, 1000);
        // renewal, nothing asked: the same two, and the laptop does not come back
        let again = choose(5000, &reg, Some(&g1), false, &[], &[]).unwrap();
        assert_eq!(ids(&again.chosen), ["cred-1", "cred-2"]);
        assert_eq!(again.note, "Same as grant of 1970-01-01 00:16.");
        // he drops the tablet; the next renewals keep it out
        let less = choose(5000, &reg, Some(&g1), false, &[], &[format!("#{}", Granted::of(&tablet).hash())]).unwrap();
        assert_eq!(ids(&less.chosen), ["cred-1"]);
        assert_eq!(less.note, format!("Changes grant of 1970-01-01 00:16. Dropped: {}.", name(&tablet)));
        let g2 = sign(&less, 2000);
        assert!(g2.text().contains("cake: 1 passkey may approve") && g2.text().contains("Dropped: tablet #"), "{}", g2.text());
        let after = choose(5000, &reg, Some(&g2), false, &[], &[]).unwrap();
        assert_eq!(ids(&after.chosen), ["cred-1"]);
        assert_eq!(after.note, "Same as grant of 1970-01-01 00:33.");
        // The grant file is the user's file. With the older grant put back in it, a renewal
        // with nothing asked takes that one's set, tablet and all: cake has no record it could
        // trust of which grant is the newest. What Bobby is shown says which grant it renews,
        // by its start, and that it is expired when it is; the tablet is named in the list.
        let back = choose(5000, &reg, Some(&g1), false, &[], &[]).unwrap();
        assert_eq!(ids(&back.chosen), ["cred-1", "cred-2"]);
        assert_eq!(back.note, "Same as grant of 1970-01-01 00:16.");
        assert_ne!(back.note, after.note);
        let t = sign(&back, 5000).text();
        assert!(t.contains("cake: 2 passkeys may approve") && t.contains("tablet #") && t.contains("Same as grant of 1970-01-01 00:16."), "{t}");
        let stale = choose(g1.expires, &reg, Some(&g1), false, &[], &[]).unwrap();
        assert_eq!(stale.note, "Same as expired grant of 1970-01-01 00:16.");
        // a passkey comes in only by name, and the signed text says which
        let more = choose(5000, &reg, Some(&g2), false, &words(&["cred-3"]), &[]).unwrap();
        assert_eq!(ids(&more.chosen), ["cred-1", "cred-3"]);
        assert_eq!(more.note, format!("Changes grant of 1970-01-01 00:33. New: {}.", name(&laptop)));
        assert!(sign(&more, 3000).text().contains("cake: 2 passkeys may approve"));
        // a passkey of the last grant that chitin no longer holds is left out, and that is said
        let gone = choose(5000, &reg[..1], Some(&g1), false, &[], &[]).unwrap();
        assert_eq!(gone.note, format!("Changes grant of 1970-01-01 00:16. Dropped: {}.", name(&tablet)));
        // the same id registered again with another key is not the passkey that was granted
        let rekeyed = testkey::labelled(&ROOT, &AGENT, &rp(), "cred-2", "tablet");
        let swapped = choose(5000, &[phone.clone(), rekeyed], Some(&g1), false, &[], &[]).unwrap();
        assert_eq!(ids(&swapped.chosen), ["cred-1"]);
        // a word that names nothing, and a grant left with no passkey, ask nothing
        assert!(choose(5000, &reg, Some(&g1), false, &words(&["watch"]), &[]).is_err());
        assert!(choose(5000, &reg, Some(&g1), false, &[], &words(&["laptop"])).is_err());
        assert!(choose(5000, &reg, Some(&g1), false, &[], &words(&["phone", "tablet"])).is_err());
    }

    #[test]
    fn two_passkeys_with_one_label_are_never_granted_together() {
        let root = testkey::spki(&ROOT);
        let a = testkey::labelled(&ROOT, &PASS, &rp(), "cred-1", "phone");
        let b = testkey::labelled(&ROOT, &AGENT, &rp(), "cred-2", "phone");
        let c = testkey::labelled(&ROOT, &PASS, &rp(), "cred-3", "tablet");
        let reg = [a.clone(), b.clone(), c];
        // the label names two: nothing is asked
        let e = choose(5000, &reg, None, false, &words(&["phone"]), &[]).unwrap_err().to_string();
        assert!(e.contains("`phone` is 2 of") && e.contains("by its hash"), "{e}");
        // all of them: nothing is asked
        let all = choose(5000, &reg, None, true, &[], &[]).unwrap();
        let e = propose_grant(&rp(), &all, 1000, 90).unwrap_err().to_string();
        assert!(e.contains("nothing was asked") && e.contains("same label"), "{e}");
        // a grant naming both does not count, whoever signed it
        let both = testkey::grant(&ROOT, &rp(), &reg[..2], 1000, 90);
        let e = both.verify(&root, &rp(), 2000, 1).unwrap_err().to_string();
        assert!(e.contains("same label"), "{e}");
        assert!(granted(&root, &rp(), &reg, Some(&both), 2000, 1).is_err());
        // named by its hash, one of them is granted, and only that one counts
        let one = choose(5000, &reg, None, false, &[format!("#{}", Granted::of(&b).hash())], &words(&[])).unwrap();
        let g = testkey::resign(&ROOT, propose_grant(&rp(), &one, 1000, 90).unwrap());
        let pk = granted(&root, &rp(), &reg, Some(&g), 2000, 1).unwrap();
        assert_eq!(pk.keys.iter().map(|(i, _)| i.as_str()).collect::<Vec<_>>(), ["cred-2"]);
    }

    /// Two phones whose names differ only at the end. The prompt tells them apart, and no
    /// lookup takes the shortened label: with the new phone's entry hidden from the
    /// credentials file, nothing short of the lost phone's own whole label, id or hash picks it.
    #[test]
    fn two_phones_named_alike_stay_apart_and_a_shortened_label_names_neither() {
        let root = testkey::spki(&ROOT);
        let lost = testkey::labelled(&ROOT, &PASS, &rp(), "cred-1", "Bobby's iPhone 15");
        let new = testkey::labelled(&ROOT, &AGENT, &rp(), "cred-2", "Bobby's iPhone 16");
        let (l, n) = (Granted::of(&lost), Granted::of(&new));
        assert_eq!(l.shown_label(), "Bobby's ..one 15");
        assert_eq!(n.shown_label(), "Bobby's ..one 16");
        // both in one grant, each under its own name
        let reg = [lost.clone(), new.clone()];
        let both = choose(5000, &reg, None, true, &[], &[]).unwrap();
        let g = testkey::resign(&ROOT, propose_grant(&rp(), &both, 1000, 90).unwrap());
        assert!(g.text().contains("Bobby's ..one 15 #") && g.text().contains("Bobby's ..one 16 #"), "{}", g.text());
        assert_eq!(granted(&root, &rp(), &reg, Some(&g), 2000, 1).unwrap().keys.len(), 2);
        // the new phone's entry is hidden: only the lost one is registered. No short form of
        // a label picks it, and the new phone's names pick nothing.
        let hidden = [lost.clone()];
        for word in ["Bobby's iPhone 1", "Bobby's iPhone", "Bobby's ..one 15", "Bobby's ..one 16", "Bobby's iPhone 16"] {
            let e = choose(5000, &hidden, None, false, &words(&[word]), &[]).unwrap_err().to_string();
            assert!(e.contains("nothing was asked"), "{word}: {e}");
        }
        let e = choose(5000, &hidden, None, false, &words(&["Bobby's ..one 15"]), &[]).unwrap_err().to_string();
        assert!(e.contains("as cake shortens it") && e.contains(&format!("'#{}'", l.hash())), "{e}");
        assert!(choose(5000, &hidden, None, false, &[format!("#{}", n.hash())], &[]).is_err());
        // with both registered the same holds, and the hash or the whole label picks one
        for word in ["Bobby's iPhone 1", "Bobby's ..one 16"] {
            assert!(choose(5000, &reg, None, false, &words(&[word]), &[]).is_err(), "{word}");
        }
        for word in [format!("#{}", n.hash()), "Bobby's iPhone 16".to_string()] {
            let one = choose(5000, &reg, None, false, &[word], &[]).unwrap();
            let g = propose_grant(&rp(), &one, 1000, 90).unwrap();
            assert_eq!(g.passkeys.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["cred-2"]);
        }
        // a word that starts with `#` is a hash and nothing else: a passkey whose label or id
        // is `#<the new phone's hash>` is not picked by it, with the new phone there or hidden
        let word = format!("#{}", n.hash());
        let by_label = testkey::labelled(&ROOT, &PASS, &rp(), "cred-3", &word);
        let by_id = testkey::labelled(&ROOT, &PASS, &rp(), &word, "tablet");
        let one = choose(5000, &[by_label.clone(), by_id.clone(), new.clone()], None, false, &[word.clone()], &[]).unwrap();
        let g = propose_grant(&rp(), &one, 1000, 90).unwrap();
        assert_eq!(g.passkeys.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["cred-2"]);
        let e = choose(5000, &[by_label, by_id], None, false, &[word.clone()], &[]).unwrap_err().to_string();
        assert!(e.contains("nothing was asked") && e.contains("is none of"), "{e}");
        // labels that still shorten alike, or differ only in spaces the prompt shows as one,
        // are not granted together, and a grant naming both does not count
        for (a, b) in [("Bobby's iPhone 15 Pro", "Bobby's iPad 15 Pro"), ("my  phone", "my phone"), ("abcdefghijklmno", "abcdefghijklmno  x")] {
            let pair = [
                testkey::labelled(&ROOT, &PASS, &rp(), "cred-1", a),
                testkey::labelled(&ROOT, &AGENT, &rp(), "cred-2", b),
            ];
            let all = choose(5000, &pair, None, true, &[], &[]).unwrap();
            let shown: Vec<String> = pair.iter().map(|c| Granted::of(c).shown_label()).collect();
            if a.starts_with("abc") {
                // these two differ in what is shown, so they may share a grant
                assert_ne!(shown[0], shown[1]);
                assert!(!propose_grant(&rp(), &all, 1000, 90).unwrap().text().contains("  "));
                continue;
            }
            assert_eq!(shown[0], shown[1], "{a}");
            let e = propose_grant(&rp(), &all, 1000, 90).unwrap_err().to_string();
            assert!(e.contains("nothing was asked") && e.contains("same label"), "{a}: {e}");
            let signed = testkey::grant(&ROOT, &rp(), &pair, 1000, 90);
            assert!(signed.verify(&root, &rp(), 2000, 1).is_err(), "{a}");
        }
    }

    #[test]
    fn a_passkey_proof_carries_a_notice_naming_the_passkey_and_the_grant() {
        let text = st("empathic/toolpath", 360, HEAD).text();
        let p = verify_passkey(&keys(), &text, &pass_proof(&text, 1000, 5), 1010, 60).unwrap();
        let n = p.notice.clone().unwrap();
        let name = Granted::of(&testkey::credential(&ROOT, &PASS, &rp(), "cred-1")).name();
        assert!(
            n.starts_with("NOTICE: a passkey") && n.contains(&text) && n.contains(&name)
                && n.contains("grant issued 1970-01-01 00:16:40 UTC, good until 1970-04-01 00:16:40 UTC"),
            "{n}"
        );
        assert_eq!(p.evidence["grant"]["issued"], 1000);
        assert_eq!(p.evidence["passkey"], name);
        assert!(serde_json::to_string(&p).unwrap().contains("\"notice\""));
        // Touch ID carries none, and its record has no such field
        let sig = testkey::sign(&ROOT, se_input(&text, N).0.as_bytes());
        let t = verify_touch_id(&testkey::spki(&ROOT), &text, N, &sig).unwrap();
        assert!(t.notice.is_none() && !serde_json::to_string(&t).unwrap().contains("notice"));
    }

    /// The check a passkey signature goes through refuses by itself, whatever its caller let
    /// through: a statement that bypasses branch rules (Bobby's real passkey over exactly it),
    /// and a set of passkeys that was not checked against a grant.
    #[test]
    fn the_passkey_check_itself_refuses_a_bypass_and_passkeys_under_no_grant() {
        let s = Statement::new("empathic/toolpath", 360, HEAD, "squash", "main", true).unwrap();
        assert!(s.text().ends_with(BYPASS_WORDS) && !st("empathic/toolpath", 360, HEAD).text().ends_with(BYPASS_WORDS));
        let e = verify_passkey(&keys(), &s.text(), &pass_proof(&s.text(), 1000, 5), 1010, 60).unwrap_err().to_string();
        assert!(e.contains("Touch ID only, never a passkey"), "{e}");
        let plain = st("empathic/toolpath", 360, HEAD).text();
        let endorsed_only = passkeys(&testkey::spki(&ROOT), &rp(), &[testkey::credential(&ROOT, &PASS, &rp(), "cred-1")]);
        assert_eq!(endorsed_only.keys.len(), 1);
        let e = verify_passkey(&endorsed_only, &plain, &pass_proof(&plain, 1000, 5), 1010, 60).unwrap_err().to_string();
        assert!(e.contains("only under a grant"), "{e}");
    }

    /// A landing that bypasses branch rules: Bobby's real, fresh passkey signature over exactly
    /// that statement is not used, no link is offered, and `--sign passkey` is refused.
    #[test]
    fn a_passkey_never_signs_a_landing_that_bypasses_branch_rules() {
        let d = tempfile::tempdir().unwrap();
        let s = Statement::new("empathic/toolpath", 360, HEAD, "squash", "main", true).unwrap();
        let (c, root) = (cfg(d.path(), None), testkey::spki(&ROOT));
        for mode in [Mode::Auto, Mode::Passkey, Mode::TouchId] {
            write_proof(d.path(), &s.id(), &pass_proof(&s.text(), now(), 5)).unwrap();
            let mut out = Vec::new();
            let e = obtain(&s, d.path(), &c, &root, mode, 0, &mut out).unwrap_err().to_string();
            let out = String::from_utf8(out).unwrap();
            assert!(e.contains("Touch ID") && e.contains("nothing was sent"), "{mode:?}: {e}");
            assert_eq!(out.matches("https://").count(), 0, "{mode:?}: {out}");
            assert!(read_request(d.path(), &s.id()).is_none(), "{mode:?}");
        }
        // in a passkey build, the same passkey signature over the same pull request without the
        // bypass does sign
        if PASSKEY {
            let plain = st("empathic/toolpath", 360, HEAD);
            write_proof(d.path(), &plain.id(), &pass_proof(&plain.text(), now(), 5)).unwrap();
            assert_eq!(obtain(&plain, d.path(), &c, &root, Mode::Auto, 0, &mut Vec::new()).unwrap().by, "passkey");
        }
    }

    /// Where no grant counts, a cancelled or missing Touch ID gives no link: the reason and what
    /// renews the grant instead.
    #[cfg(feature = "passkey")]
    #[test]
    fn with_no_grant_obtain_offers_no_link() {
        let d = tempfile::tempdir().unwrap();
        let s = st("empathic/toolpath", 360, HEAD);
        let c = cfg(d.path(), None);
        std::fs::remove_file(&c.grant).unwrap();
        let mut out = Vec::new();
        let e = obtain(&s, d.path(), &c, &testkey::spki(&ROOT), Mode::Auto, 0, &mut out).unwrap_err().to_string();
        assert!(e.contains("no passkey grant") && e.contains("cake passkeys grant"), "{e}");
        assert_eq!(String::from_utf8(out).unwrap().matches("https://").count(), 0);
    }
}
