//! The cut file (`pr/cut.toml`).

use serde::Deserialize;

#[derive(Debug, Deserialize, Clone)]
pub struct Cut {
    #[serde(default)]
    pub meta: Meta,
    #[serde(default, rename = "slice")]
    pub slices: Vec<Slice>,
    /// The fridge: hunks held back, with a reason (`[fridge]`; the old `[box]` and `[hold]` are accepted).
    #[serde(alias = "box", alias = "hold", rename = "fridge")]
    pub fridge: Hold,
}

#[derive(Debug, Deserialize, Clone, Default)]
pub struct Meta {
    pub base: Option<String>,
    pub gate: Option<String>,
    /// How long before a slice is stale: `7d` (the default), overridable per slice.
    pub stale_after: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Slice {
    pub id: String,
    pub title: String,
    /// The earlier slice this one stacks on; absent = the previous slice (or the base).
    pub base: Option<String>,
    pub body: Option<String>,
    pub take: Vec<String>,
    /// This slice's own threshold (`3d`, `2w`); absent = the plan's.
    pub stale_after: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Hold {
    pub take: Vec<String>,
    pub why: Option<String>,
    /// When the fridge was filled on purpose (`YYYY-MM-DD`). The clock of what is in it does not
    /// run; after 90 days `show --fridge` asks "still want this?".
    pub since: Option<String>,
}

impl Cut {
    pub fn parse(text: &str) -> anyhow::Result<Cut> {
        Ok(toml::from_str(text)?)
    }
}
