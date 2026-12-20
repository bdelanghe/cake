//! The `cake-land/v1` block of a sign's text: what a sign for `cake land --approval` binds, read
//! strictly (PROPOSAL-cake-land-v1-block-format, agreed by the cake#432 lane and the sign
//! executor on 2026-12-19). chitin's verifiers read the same block by the same rules.
//!
//! The signed text may begin with free prose; the block runs from its header line to its end
//! line, and the text ends exactly there (chitin#273's src/land-block.ts reads it the same way):
//!
//! ```text
//! cake-land/v1
//! approval: <12 lowercase hex>
//! operation: land
//! mode: stacked|one-at-a-time
//! lander-sha256: <64 lowercase hex>
//! expires: <YYYY-MM-DDTHH:MM:SSZ>
//! pin: <owner>/<repo>#<N>@<40 lowercase hex>
//! pin: ...
//! end cake-land/v1
//! ```
//!
//! - Exactly one header line in the text. Keys appear once each, in the order shown, one space
//!   after the colon, `\n` line ends (no `\r` anywhere), no trailing spaces. Any unknown,
//!   missing, duplicate or out-of-order line refuses.
//! - One or more `pin:` lines, all for the same repo, no pull request twice, in queue order.
//! - No line outside the block whose start, after trimming, is `pin:`, and no mention of
//!   `cake-land/` anywhere outside the block: prose may name things, but only the block counts.
//! - Nothing after `end cake-land/v1`, not even a line end.
//! - `<N>` is canonical decimal: no leading zero, no sign, not 0.
//!
//! A text that has no block, or a malformed one, is refused; it never falls back to reading
//! prose. What the block must equal is [`crate::land_prs`]'s to check: this only reads it.

pub const HEADER: &str = "cake-land/v1";
pub const END: &str = "end cake-land/v1";

/// `mode:`: how the land is run (`cake land --one-at-a-time` or not).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Stacked,
    OneAtATime,
}

impl Mode {
    pub fn word(self) -> &'static str {
        match self {
            Mode::Stacked => "stacked",
            Mode::OneAtATime => "one-at-a-time",
        }
    }
}

/// One `cake-land/v1` block, as read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandBlock {
    /// the sign's own id: chitin's intent id, minted before the text was signed
    pub approval: String,
    /// `land` is the only operation cake carries out; any other word is read, then refused
    pub operation: String,
    pub mode: Mode,
    /// the lander's sha256: well formed only, never compared by cake (the executor runs only a
    /// file whose sha256 equals it)
    pub lander_sha256: String,
    /// as written
    pub expires: String,
    /// `expires` in seconds since the epoch
    pub expires_at: i64,
    /// `owner/name` as the pins write it
    pub repo: String,
    /// (pull request, pinned head), in queue order
    pub pins: Vec<(u64, String)>,
}

fn lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A canonical decimal pull request number: digits only, no leading zero, not 0.
fn canonical_number(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || s.starts_with('0') {
        return None;
    }
    s.parse().ok()
}

/// A GitHub owner or repository name: letters, digits, `.`, `_` and `-`, not empty.
fn name_part(s: &str) -> bool {
    !s.is_empty()
        && s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// `YYYY-MM-DDTHH:MM:SSZ` exactly, as seconds since the epoch.
fn expires_of(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let shape = b.len() == 20
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'Z',
            _ => c.is_ascii_digit(),
        });
    if !shape {
        return None;
    }
    cake_core::sign_lock::unix(s)
}

/// `pin: <owner>/<repo>#<N>@<40 lowercase hex>` (the value after `pin: `).
fn pin_of(v: &str) -> Result<(String, u64, String), String> {
    let bad = || format!("`pin: {v}` is not `<owner>/<repo>#<N>@<40 lowercase hex>`");
    let (name, sha) = v.split_once('@').ok_or_else(bad)?;
    let (repo, n) = name.split_once('#').ok_or_else(bad)?;
    let (owner, rest) = repo.split_once('/').ok_or_else(bad)?;
    if !name_part(owner) || !name_part(rest) || !lower_hex(sha, 40) {
        return Err(bad());
    }
    let n = canonical_number(n)
        .ok_or_else(|| format!("`pin: {v}`: `{n}` is not a pull request number in canonical decimal"))?;
    Ok((repo.to_string(), n, sha.to_string()))
}

/// The keys before the pins, in their one order.
const KEYS: [&str; 5] = ["approval", "operation", "mode", "lander-sha256", "expires"];

/// Read the one `cake-land/v1` block of a sign's text, or why it cannot be read.
pub fn parse(text: &str) -> Result<LandBlock, String> {
    if text.contains('\r') {
        return Err("the signed text has a carriage return: its lines end in \\n only".into());
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let mut header = None;
    for (i, l) in lines.iter().enumerate() {
        if l.trim() == HEADER {
            if *l != HEADER {
                return Err(format!("line {}: `{l}` is not exactly `{HEADER}`", i + 1));
            }
            if header.is_some() {
                return Err(format!("the signed text has more than one `{HEADER}` header"));
            }
            header = Some(i);
        }
    }
    let Some(start) = header else {
        return Err(format!("the signed text has no `{HEADER}` block"));
    };
    for (i, l) in lines[..start].iter().enumerate() {
        if l.trim_start().starts_with("pin:") {
            return Err(format!(
                "line {}: a `pin:` line outside the `{HEADER}` block; only the block pins",
                i + 1
            ));
        }
        if l.trim() == END {
            return Err(format!("line {}: `{END}` before the block's header", i + 1));
        }
        if l.contains("cake-land/") {
            return Err(format!(
                "line {}: mentions `cake-land/` outside the one `{HEADER}` block",
                i + 1
            ));
        }
    }
    let mut at = start + 1;
    let mut values: Vec<&str> = vec![];
    for key in KEYS {
        let Some(line) = lines.get(at) else {
            return Err(format!("the block ends before its `{key}:` line"));
        };
        let n = at + 1;
        let Some(value) = line.strip_prefix(key).and_then(|r| r.strip_prefix(": ")) else {
            let named = line.split(':').next().unwrap_or("").trim();
            return Err(if named == key {
                format!("line {n}: `{line}` is not `{key}: <value>` with one space after the colon")
            } else if KEYS.contains(&named) || named == "pin" {
                format!(
                    "line {n}: `{named}:` where `{key}:` belongs (each key once, in the order approval, operation, mode, lander-sha256, expires, pin)"
                )
            } else {
                format!("line {n}: `{line}` is not a line of the block (`{key}:` belongs here)")
            });
        };
        if value.is_empty() || value != value.trim() {
            return Err(format!(
                "line {n}: `{key}:` has an empty value, or a space before or after it"
            ));
        }
        values.push(value);
        at += 1;
    }
    let [approval, operation, mode, lander, expires] = values[..] else {
        unreachable!("one value per key");
    };
    if !lower_hex(approval, 12) {
        return Err(format!("`approval: {approval}` is not 12 lowercase hex"));
    }
    if !operation.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') {
        return Err(format!("`operation: {operation}` is not a lowercase word"));
    }
    let mode = match mode {
        "stacked" => Mode::Stacked,
        "one-at-a-time" => Mode::OneAtATime,
        _ => return Err(format!("`mode: {mode}` is neither stacked nor one-at-a-time")),
    };
    if !lower_hex(lander, 64) {
        return Err(format!("`lander-sha256: {lander}` is not 64 lowercase hex"));
    }
    let expires_at = expires_of(expires)
        .ok_or_else(|| format!("`expires: {expires}` is not a time written YYYY-MM-DDTHH:MM:SSZ"))?;
    let mut repo: Option<String> = None;
    let mut pins: Vec<(u64, String)> = vec![];
    loop {
        let Some(line) = lines.get(at) else {
            return Err(format!("the block has no `{END}` line"));
        };
        let n = at + 1;
        at += 1;
        if *line == END {
            break;
        }
        if line.is_empty() && at == lines.len() {
            return Err(format!("the block has no `{END}` line"));
        }
        let Some(v) = line.strip_prefix("pin: ") else {
            return Err(if line.trim() == END {
                format!("line {n}: `{line}` is not exactly `{END}`")
            } else if KEYS.iter().any(|k| line.starts_with(&format!("{k}:"))) {
                format!("line {n}: `{line}`: each key once, in order, before the pins")
            } else {
                format!("line {n}: `{line}` is not a `pin: ` line nor `{END}`")
            });
        };
        let (r, pr, sha) = pin_of(v).map_err(|e| format!("line {n}: {e}"))?;
        match &repo {
            None => repo = Some(r),
            Some(first) if *first != r => {
                return Err(format!(
                    "line {n}: pins {r}, and the block's pins are all for one repo, {first}"
                ));
            }
            Some(_) => {}
        }
        if pins.iter().any(|(m, _)| *m == pr) {
            return Err(format!("line {n}: pull request {pr} is pinned twice"));
        }
        pins.push((pr, sha));
    }
    let Some(repo) = repo else {
        return Err("the block pins no pull request".into());
    };
    // nothing after the end line, not even a line end: the text ends exactly at it
    match &lines[at..] {
        [] => {}
        [""] => {
            return Err(format!(
                "text after `{END}`: a line end; the signed text ends exactly at `{END}`"
            ));
        }
        _ => return Err(format!("text after `{END}`: the block ends the signed text")),
    }
    Ok(LandBlock {
        approval: approval.to_string(),
        operation: operation.to_string(),
        mode,
        lander_sha256: lander.to_string(),
        expires: expires.to_string(),
        expires_at,
        repo,
        pins,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";
    const L: &str = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

    fn block(pins: &[&str]) -> String {
        let mut t = format!(
            "Land these two.\n\n{HEADER}\napproval: abcdef012345\noperation: land\nmode: stacked\nlander-sha256: {L}\nexpires: 2099-01-01T00:00:00Z\n"
        );
        for p in pins {
            t.push_str(&format!("pin: {p}\n"));
        }
        t.push_str(END);
        t
    }

    fn good() -> String {
        block(&[&format!("o/r#7@{A}"), &format!("o/r#8@{B}")])
    }

    #[test]
    fn a_well_formed_block_is_read_with_its_pins_in_order() {
        let b = parse(&good()).unwrap();
        assert_eq!(b.approval, "abcdef012345");
        assert_eq!(b.operation, "land");
        assert_eq!(b.mode, Mode::Stacked);
        assert_eq!(b.lander_sha256, L);
        assert_eq!(b.expires, "2099-01-01T00:00:00Z");
        assert_eq!(b.expires_at, 4_070_908_800);
        assert_eq!(b.repo, "o/r");
        assert_eq!(b.pins, vec![(7, A.to_string()), (8, B.to_string())]);
        // no prose before it is the same block
        let t = good();
        let bare = t.split_once("\n\n").unwrap().1;
        assert_eq!(parse(bare).unwrap(), b);
        let one = good().replace("mode: stacked", "mode: one-at-a-time");
        assert_eq!(parse(&one).unwrap().mode, Mode::OneAtATime);
    }

    /// Every malformed shape refuses; none falls back to prose.
    #[test]
    fn every_malformed_block_is_refused() {
        let g = good();
        let pin7 = format!("pin: o/r#7@{A}\n");
        let cases: Vec<(String, &str)> = vec![
            ("pin: o/r#7@1111\nno block at all\n".to_string(), "no `cake-land/v1` block"),
            (format!("pin: o/r#7@{A}\n"), "no `cake-land/v1` block"),
            ("just prose\n".to_string(), "no `cake-land/v1` block"),
            // missing keys
            (g.replace("operation: land\n", ""), "`mode:` where `operation:` belongs"),
            (g.replace("approval: abcdef012345\n", ""), "`operation:` where `approval:` belongs"),
            (g.replace(&format!("lander-sha256: {L}\n"), ""), "`expires:` where `lander-sha256:` belongs"),
            (g.replace("expires: 2099-01-01T00:00:00Z\n", ""), "`pin:` where `expires:` belongs"),
            // duplicate and out of order
            (g.replace("operation: land\n", "operation: land\noperation: land\n"), "`operation:` where `mode:` belongs"),
            (g.replace("operation: land\nmode: stacked\n", "mode: stacked\noperation: land\n"), "`mode:` where `operation:` belongs"),
            (g.replace(&pin7, &format!("{pin7}mode: stacked\n")), "each key once, in order"),
            // unknown keys
            (g.replace("operation: land\n", "operation: land\nbase: main\n"), "not a line of the block"),
            (g.replace(&pin7, &format!("{pin7}base: main\n")), "not a `pin: ` line"),
            // two headers
            (format!("{HEADER}\n{g}"), "more than one"),
            (format!("{g}{g}"), "more than one"),
            // text after the end line
            (format!("{g}\nthanks"), "text after"),
            // not even a line end (chitin#273)
            (format!("{g}\n"), "a line end"),
            (format!("{g}\n\n"), "text after"),
            // a pin outside the block
            (format!("{pin7}{g}"), "outside"),
            (format!("  {pin7}{g}"), "outside"),
            (format!("\t pin:o/r#7\n{g}"), "outside"),
            ("pin: in prose, no block at all".to_string(), "no `cake-land/v1` block"),
            // `cake-land/` named outside the block (chitin#273)
            (format!("see cake-land/v2 for the next format\n{g}"), "mentions `cake-land/`"),
            (format!("signed under cake-land/v1 rules\n{g}"), "mentions `cake-land/`"),
            (format!("x cake-land/v1\n{g}"), "mentions `cake-land/`"),
            // uppercase hex
            (g.replace(A, &A.replace('1', "A")), "40 lowercase hex"),
            (g.replace(&format!("@{A}"), &format!("@{}", "ABCDEF0123456789ABCDEF0123456789ABCDEF01")), "40 lowercase hex"),
            (g.replace("approval: abcdef012345", "approval: ABCDEF012345"), "12 lowercase hex"),
            (g.replace(L, &L.to_uppercase()), "64 lowercase hex"),
            // leading zero, sign, zero
            (g.replace("o/r#7@", "o/r#07@"), "canonical decimal"),
            (g.replace("o/r#7@", "o/r#+7@"), "canonical decimal"),
            (g.replace("o/r#7@", "o/r#0@"), "canonical decimal"),
            // mixed repos, a pull request twice
            (g.replace("o/r#8@", "o/other#8@"), "all for one repo"),
            (g.replace("o/r#8@", "O/R#8@"), "all for one repo"),
            (g.replace("o/r#8@", "o/r#7@"), "pinned twice"),
            // trailing spaces, extra spaces
            (g.replace("operation: land\n", "operation: land \n"), "a space before or after"),
            (g.replace("operation: land\n", "operation:  land\n"), "a space before or after"),
            (g.replace("operation: land\n", "operation:land\n"), "one space after the colon"),
            (g.replace(&pin7, &format!("pin: o/r#7@{A} \n")), "40 lowercase hex"),
            (g.replace(&format!("{HEADER}\n"), &format!("{HEADER} \n")), "not exactly"),
            (format!("{g} "), "not exactly"),
            // CRLF
            (g.replace('\n', "\r\n"), "carriage return"),
            // other malformed values
            (g.replace("mode: stacked", "mode: Stacked"), "neither stacked nor one-at-a-time"),
            (g.replace("2099-01-01T00:00:00Z", "2099-01-01 00:00:00Z"), "YYYY-MM-DDTHH:MM:SSZ"),
            (g.replace("2099-01-01T00:00:00Z", "2099-01-01T00:00:00+00:00"), "YYYY-MM-DDTHH:MM:SSZ"),
            (g.replace("2099-01-01T00:00:00Z", "2099-13-01T00:00:00Z"), "YYYY-MM-DDTHH:MM:SSZ"),
            (g.replace(&pin7, "").replace(&format!("pin: o/r#8@{B}\n"), ""), "pins no pull request"),
            (g.replace(END, ""), "no `end cake-land/v1` line"),
            (g.replace(&format!("\n{END}"), ""), "no `end cake-land/v1` line"),
            (g.replace("o/r#7@", "r#7@"), "is not `<owner>/<repo>"),
        ];
        for (text, said) in cases {
            let e = parse(&text).expect_err(&text);
            assert!(e.contains(said), "{text:?}: {e}");
        }
    }
}
