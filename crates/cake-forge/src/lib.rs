//! cake's own vocabulary for a code forge, and the one trait a forge implements. A change request
//! is what GitHub calls a pull request and GitLab a merge request. Nothing here names a forge,
//! builds a URL or reads a forge's JSON: planning, diffing, status and landing work on these types,
//! and each forge (`cake-gh`, `cake-gitlab`) translates them to its own wire.

pub mod forge;
pub mod land;
pub mod ops;
pub mod proxy;
pub mod want;

pub use forge::*;
pub use land::*;
pub use ops::*;
pub use want::*;

use serde::Serialize;

/// A change request, as much of it as cake reads.
#[derive(Debug, Clone, PartialEq)]
pub struct ChangeRequest {
    pub number: u64,
    pub head: String,
    pub base: String,
    pub title: String,
    pub body: String,
    pub draft: bool,
    /// `open` or `closed`
    pub state: String,
    /// the forge's own id for it, opaque to cake (what a forge needs to change its draft state)
    pub handle: String,
    /// logins
    pub assignees: Vec<String>,
    /// requested reviewers' logins (a reviewer who has already reviewed is no longer requested)
    pub reviewers: Vec<String>,
    /// label names
    pub labels: Vec<String>,
    /// the head commit (what a merge must still find there)
    pub head_sha: String,
}

/// A chain of change requests the forge itself keeps together (a native stack), bottom to top.
#[derive(Debug, Clone, PartialEq)]
pub struct Stack {
    pub number: u64,
    pub changes: Vec<u64>,
}

/// One way the forge differs from what the cake serves.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Difference {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<u64>,
    /// `change` (no open change request), `base`, `title`, `body`, `draft`, `stack`, `unserved` (an
    /// open change request on a slice's branch that no slice serves)
    pub field: String,
    /// what the forge has
    pub forge: serde_json::Value,
    pub cake: serde_json::Value,
}

impl std::fmt::Display for Difference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use serde_json::Value;
        let who = match (&self.change, &self.slice) {
            (Some(n), Some(s)) => format!("#{n} {s}"),
            (None, Some(s)) => s.clone(),
            (Some(n), None) => format!("#{n}"),
            (None, None) => "stack".into(),
        };
        let show = |v: &Value| match v {
            Value::String(s) if s.len() > 60 || s.contains('\n') => {
                format!("({} chars)", s.chars().count())
            }
            Value::String(s) => s.clone(),
            v => v.to_string(),
        };
        write!(
            f,
            "{who}: {}: forge {} -> cake {}",
            self.field,
            show(&self.forge),
            show(&self.cake)
        )
    }
}

/// What a forge cannot do, said as a typed error (never a silent no-op). Downcast it from an
/// `anyhow::Error` to tell it from a failure.
#[derive(Debug, Clone, PartialEq)]
pub struct Unsupported {
    pub forge: String,
    pub what: String,
}

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} does not support {}", self.forge, self.what)
    }
}

impl std::error::Error for Unsupported {}

impl Unsupported {
    pub fn new(forge: &str, what: &str) -> anyhow::Error {
        anyhow::Error::new(Unsupported {
            forge: forge.into(),
            what: what.into(),
        })
    }
}
