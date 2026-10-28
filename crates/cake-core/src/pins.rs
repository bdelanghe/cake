//! Pins: "there is a time for planning and then there is what already happened". A slice is
//! drafted (free to change), then pinned: `cake pin <slice>` records its tree and the sha256 of its
//! derived PR body in `cake.pins`; `cake serve pr` marks a pinned slice's PR ready for review; and
//! `cake ice --check` fails when a pinned slice's tree or body moved, until `cake unpin <slice>`.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pin {
    pub slice: String,
    pub tree: String,
    pub body_sha256: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pins {
    #[serde(default, rename = "pin")]
    pub pins: Vec<Pin>,
}

pub fn sha256(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

impl Pins {
    /// The pins file at `path`; none when it does not exist.
    pub fn load(path: &str) -> Result<Pins> {
        match std::fs::read_to_string(path) {
            Ok(t) => Ok(toml::from_str(&t)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Pins::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, path: &str) -> Result<()> {
        if self.pins.is_empty() {
            match std::fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => return Ok(()),
            }
        }
        std::fs::write(path, toml::to_string(self)?)?;
        Ok(())
    }

    pub fn get(&self, slice: &str) -> Option<&Pin> {
        self.pins.iter().find(|p| p.slice == slice)
    }

    /// Pin `slice` at `tree` and `body` (replacing an older pin of it).
    pub fn pin(&mut self, slice: &str, tree: &str, body: &str) {
        self.pins.retain(|p| p.slice != slice);
        self.pins.push(Pin {
            slice: slice.into(),
            tree: tree.into(),
            body_sha256: sha256(body),
        });
    }

    /// Whether `slice` was pinned (and is no longer).
    pub fn unpin(&mut self, slice: &str) -> bool {
        let before = self.pins.len();
        self.pins.retain(|p| p.slice != slice);
        self.pins.len() != before
    }

    /// Why the pinned slices no longer match `now`: (slice, tree, body) triples. Empty = held.
    pub fn moved(&self, now: &[(String, String, String)]) -> Vec<String> {
        let mut why = vec![];
        for p in &self.pins {
            match now.iter().find(|(s, _, _)| *s == p.slice) {
                None => why.push(format!("{}: pinned, but no longer a slice", p.slice)),
                Some((_, tree, body)) => {
                    if *tree != p.tree {
                        why.push(format!(
                            "{}: pinned at tree {}, now {} (cake unpin {} to change it)",
                            p.slice, p.tree, tree, p.slice
                        ));
                    }
                    if sha256(body) != p.body_sha256 {
                        why.push(format!(
                            "{}: pinned, but its PR body changed (cake unpin {} to change it)",
                            p.slice, p.slice
                        ));
                    }
                }
            }
        }
        why
    }
}
