//! The small command-line helpers every verb shares (`out`, `arg`, `valued`, `account_home`,
//! `land_github_base`). They live here, not in `main.rs`, so a module on the `cake land` path
//! reaches them without reaching the crate root, which holds the box and cargo dispatch that
//! calls the by-design `caller_*` escapes (`tests/seal_scan.rs` checks that reachability).

use anyhow::{Result, bail};
use std::path::PathBuf;

/// Write to stdout, [`cake_core::seal::redact`]ed (no URL's userinfo is printed); a closed pipe
/// (`cake list | head`) ends the verb quietly, as other tools do.
pub(crate) fn out(s: &str) {
    use std::io::Write;
    let s = cake_core::seal::redact(s);
    let mut o = std::io::stdout().lock();
    if let Err(e) = o.write_all(s.as_bytes()).and_then(|()| o.flush()) {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            std::process::exit(0);
        }
        panic!("failed printing to stdout: {e}");
    }
}

/// The GitHub base for `cake land`: a release build ignores `CAKE_GITHUB` and takes `gh` alone,
/// refusing any other `--github` ([`cake_gh::client::land_base`]).
pub(crate) fn land_github_base(args: &[String]) -> Result<String> {
    let flag = args
        .iter()
        .position(|a| a == "--github")
        .and_then(|i| args.get(i + 1));
    cake_gh::client::land_base(flag.map(String::as_str))
}

/// The home directory of the account cake runs as, from the password database (`getpwuid_r`),
/// never `$HOME`.
pub(crate) fn account_home() -> Result<PathBuf> {
    cake_core::pinned_tools::account_home()
}

pub(crate) fn arg(args: &[String], flag: &str, default: &str) -> String {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| default.to_string())
}

/// Refuse `flag` given with nothing after it, or with an empty value (`--expect-plan "$SHA"`
/// with SHA unset). For a flag that gates or narrows a send, [`arg`]'s default is the open
/// position: no `--expect-plan` is "no gate", no `--only` is "every slice". A flag that is there
/// but empty must not read as a flag that is not there.
pub(crate) fn valued(args: &[String], flag: &str) -> Result<()> {
    for (i, a) in args.iter().enumerate() {
        if a == flag && args.get(i + 1).is_none_or(|v| v.is_empty()) {
            bail!("{flag} is given without a value; nothing was done");
        }
    }
    Ok(())
}

/// The flags of one verb, each read once and in its place ([`flags`]).
pub(crate) struct Flags {
    values: Vec<(String, String)>,
    bare: Vec<String>,
}

impl Flags {
    /// The value of a valued flag, when it was given.
    pub(crate) fn get(&self, flag: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(k, _)| k == flag)
            .map(|(_, v)| v.as_str())
    }

    /// Whether a bare flag was given.
    pub(crate) fn has(&self, flag: &str) -> bool {
        self.bare.iter().any(|b| b == flag)
    }
}

/// Reads `args[from..]` as flags and nothing else. A flag in `valued` takes the next word as
/// its value, and that word is then not a flag: `--why --apply` is a `--why` without a value,
/// never an `--apply`. A value is not empty and does not start with `--`. A flag in `bare`
/// stands alone. A flag given twice, and any other word, is an error. So a bare flag that
/// authorizes a send (`--apply`) is read only where it stands as a word of its own.
pub(crate) fn flags(
    args: &[String],
    from: usize,
    valued: &[&str],
    bare: &[&str],
    usage: &str,
) -> Result<Flags> {
    let mut out = Flags {
        values: Vec::new(),
        bare: Vec::new(),
    };
    let mut i = from;
    while i < args.len() {
        let a = args[i].as_str();
        if valued.contains(&a) {
            let value = args
                .get(i + 1)
                .filter(|v| !v.is_empty() && !v.starts_with("--"));
            let Some(value) = value else {
                bail!("{a} is given without a value; nothing was done. {usage}");
            };
            if out.get(a).is_some() {
                bail!("{a} is given twice; nothing was done. {usage}");
            }
            out.values.push((a.to_string(), value.clone()));
            i += 2;
        } else if bare.contains(&a) {
            if out.has(a) {
                bail!("{a} is given twice; nothing was done. {usage}");
            }
            out.bare.push(a.to_string());
            i += 1;
        } else {
            bail!("`{a}` is not a flag of this verb; nothing was done. {usage}");
        }
    }
    Ok(out)
}

#[cfg(test)]
mod flag_tests {
    use super::flags;

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn a_flags_value_is_never_read_as_a_bare_flag() {
        // `--why --apply`: the value is missing, and `--apply` is not taken from its place
        let e = flags(&words("--why --apply"), 0, &["--why"], &["--apply"], "U").err().unwrap();
        assert!(e.to_string().contains("--why is given without a value"), "{e}");
        let f = flags(&words("--why apply"), 0, &["--why"], &["--apply"], "U").unwrap();
        assert!(!f.has("--apply"));
        assert_eq!(f.get("--why"), Some("apply"));
        let f = flags(&words("--why x --apply"), 0, &["--why"], &["--apply"], "U").unwrap();
        assert!(f.has("--apply"));
    }

    #[test]
    fn a_doubled_flag_an_unknown_word_and_an_empty_value_are_errors() {
        for bad in ["--why a --why b", "--apply --apply", "--force", "stray", "--why"] {
            assert!(flags(&words(bad), 0, &["--why"], &["--apply"], "U").is_err(), "{bad}");
        }
        let empty = vec!["--why".to_string(), String::new()];
        assert!(flags(&empty, 0, &["--why"], &["--apply"], "U").is_err());
    }
}
