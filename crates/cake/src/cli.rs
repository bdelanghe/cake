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
