//! `cake hub gh-config --dir D [--socket PATH] [--apply]`, `cake hub gh-config --dir D --check`:
//! a gh config directory that sends gh's calls to the hub (cake-gh `hub::gh_config`). A dry run
//! unless `--apply`. It changes no caller: a caller uses the directory only once its own
//! environment sets `GH_CONFIG_DIR` to it.

use anyhow::{Result, anyhow, bail};
use cake_gh::hub::{self, gh_config};

use crate::locate::quoted;

const USAGE: &str = "usage: cake hub gh-config --dir D [--socket PATH] [--apply]\n       cake hub gh-config --dir D --check";

/// gh checks for a sign-in of its own before it sends anything; the hub drops whatever it is.
const TOKEN_NOTE: &str = "gh still wants a token of its own before it sends, so a caller with none sets GH_TOKEN to any placeholder: the hub drops it and sends its own";

/// Run the verb. The exit code: 0, or 1 when `--check` finds that gh would not reach a hub.
pub fn run(args: &[String]) -> Result<i32> {
    crate::cli::valued(args, "--dir")?;
    crate::cli::valued(args, "--socket")?;
    let dir = crate::cli::arg(args, "--dir", "");
    if dir.is_empty() {
        bail!("{USAGE}");
    }
    let dir = std::path::absolute(&dir)?;
    let apply = args.iter().any(|a| a == "--apply");
    if args.iter().any(|a| a == "--check") {
        if apply {
            bail!("--check only reads; give it without --apply");
        }
        return Ok(match gh_config::check(&dir, gh_config::CHECK_TIMEOUT) {
            Ok(line) => {
                crate::cli::out(&format!("{line}\n"));
                0
            }
            Err(e) => {
                crate::cli::out(&format!("no: {e:#}\n"));
                1
            }
        });
    }
    // the same default `cake hub proxy` binds
    let socket = match crate::cli::arg(args, "--socket", "").as_str() {
        "" => hub::default_socket(std::env::var_os("XDG_STATE_HOME"), std::env::var_os("HOME"))
            .ok_or_else(|| anyhow!("no --socket given, and neither XDG_STATE_HOME nor HOME is set"))?,
        s => std::path::absolute(s)?,
    };
    let p = gh_config::plan(&dir, &socket)?;
    let env_line = format!("GH_CONFIG_DIR={}", quoted(&dir.to_string_lossy()));
    let kept = match p.kept.as_slice() {
        [] => String::new(),
        k => format!("; keeping {}", k.join(", ")),
    };
    let was = p.was.as_deref().map(|w| format!("; it named {w}")).unwrap_or_default();
    if !p.changes() {
        crate::cli::out(&format!(
            "already: {} sends gh to {}; nothing to write\n{env_line}\n",
            p.file.display(),
            p.socket
        ));
        return Ok(0);
    }
    if !apply {
        let mut s = format!(
            "would write {} ({}, 0600, in a 0700 directory){kept}{was}:\n",
            p.file.display(),
            match (p.exists, p.loose) {
                (_, true) => "replacing the file there, which is not this user's own 0600 file",
                (true, false) => "replacing the file there",
                (false, false) => "new",
            }
        );
        for l in p.text.lines() {
            s += &format!("  {l}\n");
        }
        s += &format!("then gh run with {env_line} calls GitHub through {}; {TOKEN_NOTE}\n", p.socket);
        s += &format!(
            "cake hub gh-config --dir {} --socket {} --apply\n",
            quoted(&dir.to_string_lossy()),
            quoted(&p.socket)
        );
        crate::cli::out(&s);
        return Ok(0);
    }
    gh_config::apply(&p)?;
    crate::cli::out(&format!(
        "wrote {}: {}: {}{kept}{was}\n{env_line}\n",
        p.file.display(),
        gh_config::SOCKET_KEY,
        p.socket
    ));
    Ok(0)
}
