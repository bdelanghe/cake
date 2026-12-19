//! The programs cake runs by one exact path, fixed when cake is built: the nix build (flake.nix)
//! sets `CAKE_GIT_BIN` and `CAKE_GH_BIN` to store paths, and they are compiled in here. Nothing
//! at run time chooses them: no PATH, no profile under the home, no fallback. A cake built
//! without them (a plain `cargo build`) has none, and a verb that needs one refuses.

/// git's store path, as the nix build compiled it in.
pub const GIT: Option<&str> = option_env!("CAKE_GIT_BIN");

/// gh's store path, as the nix build compiled it in.
pub const GH: Option<&str> = option_env!("CAKE_GH_BIN");

/// The pinned path of `name`, or the refusal for a cake built without it. An empty value counts
/// as not set.
pub fn pinned(value: Option<&'static str>, name: &str) -> anyhow::Result<&'static str> {
    match value {
        Some(p) if !p.is_empty() => Ok(p),
        _ => anyhow::bail!("this cake was built without its pinned {name}; build it with nix"),
    }
}

/// git's pinned path, or the refusal.
pub fn git() -> anyhow::Result<&'static str> {
    pinned(GIT, "git")
}

/// gh's pinned path, or the refusal.
pub fn gh() -> anyhow::Result<&'static str> {
    pinned(GH, "gh")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_not_compiled_in_is_refused_and_never_looked_for() {
        for missing in [None, Some("")] {
            let e = format!("{:#}", pinned(missing, "git").unwrap_err());
            assert_eq!(e, "this cake was built without its pinned git; build it with nix");
        }
        assert_eq!(pinned(Some("/nix/store/x-git/bin/git"), "git").unwrap(), "/nix/store/x-git/bin/git");
    }
}
