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
}

#[derive(Debug, Deserialize, Clone)]
pub struct Slice {
    pub id: String,
    pub title: String,
    /// The earlier slice this one stacks on; absent = the previous slice (or the base).
    pub base: Option<String>,
    pub body: Option<String>,
    pub take: Vec<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Hold {
    pub take: Vec<String>,
    pub why: Option<String>,
}

impl Cut {
    pub fn parse(text: &str) -> anyhow::Result<Cut> {
        Ok(toml::from_str(text)?)
    }
}
