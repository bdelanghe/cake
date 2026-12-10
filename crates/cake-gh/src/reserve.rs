//! The reserve rule: the last [`RESERVE`] of each of GitHub's hourly pools are kept for key runs.
//!
//! One rule for both places that apply it: `cake budget` (crates/cake/src/budget.rs), which reads
//! `GET /rate_limit` and tells a script to go or wait, and the hub proxy's Budget layer
//! (`hub::budget`, feature `hub`), which refuses a background call that would cut into the reserve. Pure: no
//! reads, no clock.

use serde::Serialize;

/// What is kept of each pool, each hour, for runs under the owner's key.
pub const RESERVE: u64 = 1500;

/// One of GitHub's hourly pools, as `GET /rate_limit` gives it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Pool {
    /// `cake budget` names `rest` (GitHub's `core`) and `graphql`; the hub keeps GitHub's own
    /// names (`core`, `graphql`, `search`, …)
    pub name: String,
    pub limit: u64,
    pub remaining: u64,
    /// when the pool is full again, Unix seconds
    pub reset: u64,
}

/// Who is asking to spend.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Caller {
    /// a run under the owner's key: `cake land`, a signed serve
    KeyRun,
    /// anything else: a session reading a pull request, the shop snapshot
    #[default]
    Background,
}

/// Whether a caller may spend from a pool now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Go,
    /// not before `until` (Unix seconds), when the pool resets
    Wait { until: u64 },
}

/// What is kept of `pool` for key runs: [`RESERVE`], or half of a pool too small to hold it.
pub fn reserve_of(pool: &Pool) -> u64 {
    RESERVE.min(pool.limit / 2)
}

/// May `who` spend from `pool`? A key run may while anything is left; a background caller may
/// while more than the reserve is left.
pub fn verdict(pool: &Pool, who: Caller) -> Verdict {
    let floor = match who {
        Caller::KeyRun => 0,
        Caller::Background => reserve_of(pool),
    };
    if pool.remaining > floor {
        Verdict::Go
    } else {
        Verdict::Wait { until: pool.reset }
    }
}
