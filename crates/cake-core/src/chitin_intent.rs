//! Reading and spending one of Bobby's signs at chitin (`chitin intent verify`), for a cake verb
//! whose signed text ends in a `cake-<verb>/v1` block.
//!
//! chitin checks the signature, the signer and that the subject (`git:<commit>`) appears in the
//! text, and it spends the sign once (`--consume <executor>`). From chitin#273 it also parses a
//! `cake-pr-open/v1` block itself, binds the approval id, commit and expiry, and spends in one
//! ledger, `instances/v1`, which its JSON names as `"ledger"`; cake refuses any verdict that does
//! not name that ledger ([`crate::chitin_ledger::require`]). The block's equality with what cake is about
//! to do stays cake's own check too ([`block_fields`] reads it strictly), and where chitin's JSON
//! carries its own parse (`"block"`) the caller holds it to cake's. chitin runs sealed ([`crate::sealed_git::Sealed::command`]):
//! by absolute path, with `CHITIN_STATE_DIR` set to the state directory the caller names and
//! nothing else from the caller's environment.

use std::path::Path;

use anyhow::{Context, Result, ensure};

use crate::sealed_git::Sealed;

/// What chitin answered to `intent verify --json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// chitin exited 0
    pub exit_ok: bool,
    pub ok: bool,
    pub id: Option<String>,
    pub signer: Option<String>,
    pub text_sha256: Option<String>,
    pub authorizes: Option<bool>,
    /// `consumed.executor`: the executor this call spent the sign under
    pub executor: Option<String>,
    /// `ledger`: the spend ledger chitin answered from (only [`crate::chitin_ledger::LEDGER`] is
    /// accepted, [`crate::chitin_ledger::require`])
    pub ledger: Option<String>,
    /// `block`: chitin's own parse of the signed block, when its JSON carries one
    pub block: Option<serde_json::Value>,
    pub reason: String,
}

/// `chitin intent verify <id> --subject git:<commit> [--consume <executor>] --json`, sealed. The
/// subject is the commit alone: chitin also matches any 8+ hex run of it in the text, which is
/// harmless only because the caller compares the block's commit with it exactly.
pub fn verify(
    sealed: &Sealed,
    chitin: &Path,
    state: &Path,
    id: &str,
    commit: &str,
    consume: Option<&str>,
) -> Result<Verdict> {
    let mut cmd = sealed.command(chitin);
    cmd.env("CHITIN_STATE_DIR", state)
        .args(["intent", "verify", id, "--subject", &format!("git:{commit}")]);
    if let Some(executor) = consume {
        cmd.args(["--consume", executor]);
    }
    let out = cmd
        .arg("--json")
        .output()
        .with_context(|| format!("run {} intent verify", chitin.display()))?;
    let detail = || {
        let m = if out.stderr.is_empty() { &out.stdout } else { &out.stderr };
        format!("{}: {}", out.status, String::from_utf8_lossy(m).trim())
    };
    let v: serde_json::Value = serde_json::from_slice(&out.stdout)
        .with_context(|| format!("chitin's verdict cannot be read ({})", detail()))?;
    let s = |key: &str| v[key].as_str().map(str::to_owned);
    Ok(Verdict {
        exit_ok: out.status.success(),
        ok: v["ok"].as_bool() == Some(true),
        id: s("id"),
        signer: s("signer"),
        text_sha256: s("text_sha256"),
        authorizes: v["authorizes"].as_bool(),
        executor: v["consumed"]["executor"].as_str().map(str::to_owned),
        ledger: s("ledger"),
        block: v.get("block").filter(|b| !b.is_null()).cloned(),
        reason: s("reason").unwrap_or_else(detail),
    })
}

/// The signed text chitin stored for `id` (`<state>/approved/<id>.json`, `frame.text`, the record
/// `chitin approve` writes). Trust it only when its sha256 is the verdict's `text_sha256`.
pub fn approved_text(state: &Path, id: &str) -> Result<String> {
    let path = state.join("approved").join(format!("{id}.json"));
    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&path).with_context(|| format!("read {}", path.display()))?,
    )
    .with_context(|| format!("parse {}", path.display()))?;
    ensure!(
        record["id"].as_str() == Some(id),
        "the approval record at {} does not name {id}",
        path.display()
    );
    record["frame"]["text"]
        .as_str()
        .map(str::to_owned)
        .with_context(|| format!("no signed text in {}", path.display()))
}

/// A sign id as chitin writes it: 12 lowercase hex.
pub fn is_approval_id(s: &str) -> bool {
    s.len() == 12 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `YYYY-MM-DDTHH:MM:SSZ` as unix seconds; `None` for anything else.
pub fn utc_seconds(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() != 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'Z'
    {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        s.get(r)
            .filter(|d| d.bytes().all(|c| c.is_ascii_digit()))
            .and_then(|d| d.parse().ok())
    };
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days_in = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1..=12).contains(&mo) || d < 1 || d > days_in[(mo - 1) as usize] || h > 23 || mi > 59 || se > 59 {
        return None;
    }
    // days since 1970-01-01 (Howard Hinnant's days_from_civil)
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((mo + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    u64::try_from(days * 86_400 + h * 3_600 + mi * 60 + se).ok()
}

/// The values of the `kind` block (`kind` like `cake-pr-open/v1`) at the very end of `text`, in
/// `keys` order: the line `kind`, one `<key>: <value>` line per key in that order (a value is
/// non-empty and holds no whitespace), the line `end <kind>`, and nothing after it, not even a
/// newline. The text mentions `kind`'s family (`cake-pr-open/`) only in those two lines and
/// never any of `others` (another family, such as `cake-land/`, which chitin refuses outright).
pub fn block_fields<'t>(text: &'t str, kind: &str, keys: &[&str], others: &[&str]) -> Result<Vec<&'t str>> {
    let family = kind.split_once('/').map(|(f, _)| f).unwrap_or(kind);
    let family = format!("{family}/");
    for o in others {
        ensure!(!text.contains(o), "the text mentions {o}");
    }
    ensure!(
        text.matches(family.as_str()).count() == 2,
        "the text mentions {family} outside its one block"
    );
    let end = format!("end {kind}");
    let lines: Vec<&str> = text.split('\n').collect();
    let n = keys.len() + 2;
    ensure!(lines.len() >= n, "the text is too short to end in a {kind} block");
    let block = &lines[lines.len() - n..];
    ensure!(
        block[n - 1] == end,
        "the text does not end with the line `{end}` (nothing may follow it)"
    );
    ensure!(
        block[0] == kind,
        "the block does not start with `{kind}`, or has a line too many or too few"
    );
    let mut values = Vec::with_capacity(keys.len());
    for (line, key) in block[1..n - 1].iter().zip(keys) {
        let value = line
            .strip_prefix(key)
            .and_then(|r| r.strip_prefix(": "))
            .with_context(|| format!("the block line {line:?} is not `{key}: <value>`"))?;
        ensure!(
            !value.is_empty() && !value.contains(char::is_whitespace),
            "the block's {key} {value:?} is empty or holds whitespace"
        );
        values.push(value);
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_utc_time_is_read_exactly_or_not_at_all() {
        assert_eq!(utc_seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(utc_seconds("2027-01-15T08:00:00Z"), Some(1_800_000_000));
        assert_eq!(utc_seconds("2024-02-29T00:00:00Z"), Some(1_709_164_800));
        for bad in [
            "2023-02-29T00:00:00Z",
            "2027-01-15 08:00:00Z",
            "2027-01-15T08:00:00",
            "2027-01-15T08:00:00+00:00",
            "2027-13-01T00:00:00Z",
            "2027-01-15T24:00:00Z",
            "+027-01-15T08:00:00Z",
        ] {
            assert_eq!(utc_seconds(bad), None, "{bad}");
        }
    }

    #[test]
    fn approval_ids_are_twelve_lowercase_hex() {
        assert!(is_approval_id("0123456789ab"));
        for bad in ["0123456789AB", "0123456789a", "0123456789abc", "0123456789ag", ""] {
            assert!(!is_approval_id(bad), "{bad}");
        }
    }

    const KIND: &str = "cake-x/v1";

    #[test]
    fn a_block_is_read_strictly() {
        let good = "Prose above.\ncake-x/v1\na: 1\nb: two\nend cake-x/v1";
        assert_eq!(block_fields(good, KIND, &["a", "b"], &["cake-land/"]).unwrap(), ["1", "two"]);
        for bad in [
            "cake-x/v1\na: 1\nb: two\nend cake-x/v1\n",
            "cake-x/v1\nb: two\na: 1\nend cake-x/v1",
            "cake-x/v1\na: 1\nend cake-x/v1",
            "cake-x/v1\na: 1\nb: two\nc: 3\nend cake-x/v1",
            "cake-x/v1\na: 1\nb: t o\nend cake-x/v1",
            "cake-x/v1\na: 1\nb: \nend cake-x/v1",
            "cake-x/v1\na:1\nb: two\nend cake-x/v1",
            "see cake-x/v0\ncake-x/v1\na: 1\nb: two\nend cake-x/v1",
            "cake-land/v1\ncake-x/v1\na: 1\nb: two\nend cake-x/v1",
            "cake-x/v1\na: 1\nb: two\r\nend cake-x/v1",
        ] {
            assert!(block_fields(bad, KIND, &["a", "b"], &["cake-land/"]).is_err(), "{bad:?}");
        }
    }
}
