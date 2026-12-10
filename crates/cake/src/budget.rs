//! `cake budget`: how much of GitHub's hourly limits is left, and whether a caller may spend it.
//!
//! GitHub gives one account 5,000 REST requests and 5,000 GraphQL points an hour, shared by
//! everything that uses that account: a landing run under the owner's key, and every session
//! that polls a pull request. On 2026-12-10 the pollers spent the hour's REST budget and a
//! landing run died on "API rate limit exceeded". So the last [`RESERVE`] of each pool are kept
//! for key runs (a landing, a signed serve): a background reader that would cut into them is
//! told to wait until the pool resets, and a key run is never told to wait while anything is
//! left.
//!
//! Reading the budget costs none of the hourly limits: `GET /rate_limit` is outside them. GitHub
//! may still count it toward its secondary limits, so it is read once per pass, never in a tight
//! loop.
//!
//! This is the rule and the command only. Nothing here makes another cake verb wait yet; the
//! verbs that read GitHub take it up one by one.

use anyhow::{Result, bail};
use serde::Serialize;
use serde_json::Value;

/// What is kept of each pool, each hour, for runs under the owner's key.
pub const RESERVE: u64 = 1500;

/// One of GitHub's hourly pools, as `GET /rate_limit` gives it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Pool {
    /// `rest` (GitHub's `core`) or `graphql`
    pub name: String,
    pub limit: u64,
    pub remaining: u64,
    /// when the pool is full again, Unix seconds
    pub reset: u64,
}

/// Who is asking to spend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// a run under the owner's key: `cake land`, a signed serve
    KeyRun,
    /// anything else: a session reading a pull request, the shop snapshot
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

/// The two pools of a `GET /rate_limit` answer: `resources.core` as `rest`, and
/// `resources.graphql`. An answer without them is an error, never a pool assumed full.
pub fn parse(v: &Value) -> Result<Vec<Pool>> {
    let mut pools = vec![];
    for (key, name) in [("core", "rest"), ("graphql", "graphql")] {
        let p = &v["resources"][key];
        let field = |f: &str| p[f].as_u64();
        let (Some(limit), Some(remaining), Some(reset)) =
            (field("limit"), field("remaining"), field("reset"))
        else {
            bail!("GitHub's rate limit answer has no `resources.{key}` with limit, remaining and reset");
        };
        pools.push(Pool {
            name: name.to_string(),
            limit,
            remaining,
            reset,
        });
    }
    Ok(pools)
}

/// `HH:MM UTC` of a Unix time.
fn clock(unix: u64) -> String {
    format!("{:02}:{:02} UTC", unix % 86_400 / 3600, unix % 3600 / 60)
}

/// One line for a pool, result first: `ok: ...` when `who` may spend, `wait: ...` when not.
pub fn line(pool: &Pool, who: Caller, now: u64) -> String {
    let left = format!("{} {} of {} left", pool.name, pool.remaining, pool.limit);
    let mins = pool.reset.saturating_sub(now).div_ceil(60);
    let resets = format!("resets {} (in {mins} min)", clock(pool.reset));
    match verdict(pool, who) {
        Verdict::Go => format!("ok: {left}, {resets}"),
        Verdict::Wait { .. } if pool.remaining == 0 => format!("wait: {left}, {resets}"),
        Verdict::Wait { .. } => format!(
            "wait: {left}; the last {} are kept for runs under the owner's key; {resets}",
            reserve_of(pool)
        ),
    }
}

/// The pools as GitHub says them now, through `github` (`gh`, or a loopback fakehub).
pub fn read(github: &str) -> Result<Vec<Pool>> {
    let (status, v) = cake_gh::client::send(
        github,
        &cake_gh::Request {
            method: "GET".into(),
            path: "/rate_limit".into(),
            body: Value::Null,
            slice: None,
        },
    )?;
    if status >= 300 {
        bail!("GET /rate_limit -> {status}: {v}");
    }
    parse(&v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool(remaining: u64) -> Pool {
        Pool {
            name: "rest".into(),
            limit: 5000,
            remaining,
            reset: 1_797_002_411,
        }
    }

    #[test]
    fn githubs_answer_gives_the_rest_and_graphql_pools() {
        let v = serde_json::json!({
            "resources": {
                "core": {"limit": 5000, "used": 1481, "remaining": 3519, "reset": 1797002411u64},
                "graphql": {"limit": 5000, "used": 232, "remaining": 4768, "reset": 1797002448u64},
                "search": {"limit": 30, "used": 0, "remaining": 30, "reset": 1796998871u64}
            },
            "rate": {"limit": 5000, "used": 1481, "remaining": 3519, "reset": 1797002411u64}
        });
        let p = parse(&v).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!((p[0].name.as_str(), p[0].remaining, p[0].limit), ("rest", 3519, 5000));
        assert_eq!((p[1].name.as_str(), p[1].remaining, p[1].reset), ("graphql", 4768, 1_797_002_448));
    }

    #[test]
    fn an_answer_without_the_pools_is_an_error_not_a_full_pool() {
        let e = parse(&serde_json::json!({"message": "Bad credentials"})).unwrap_err();
        assert!(format!("{e}").contains("resources.core"), "{e}");
        let e = parse(&serde_json::json!({"resources": {"core": {"limit": 5000}}})).unwrap_err();
        assert!(format!("{e}").contains("resources.core"), "{e}");
    }

    #[test]
    fn a_background_caller_waits_at_the_reserve_and_a_key_run_does_not() {
        assert_eq!(verdict(&pool(1501), Caller::Background), Verdict::Go);
        assert_eq!(
            verdict(&pool(1500), Caller::Background),
            Verdict::Wait { until: 1_797_002_411 }
        );
        assert_eq!(verdict(&pool(1500), Caller::KeyRun), Verdict::Go);
        assert_eq!(verdict(&pool(1), Caller::KeyRun), Verdict::Go);
    }

    #[test]
    fn nobody_spends_from_an_empty_pool() {
        for who in [Caller::KeyRun, Caller::Background] {
            assert_eq!(verdict(&pool(0), who), Verdict::Wait { until: 1_797_002_411 });
        }
    }

    #[test]
    fn a_small_pool_keeps_half_not_more_than_it_has() {
        let small = Pool {
            name: "rest".into(),
            limit: 60,
            remaining: 31,
            reset: 0,
        };
        assert_eq!(reserve_of(&small), 30);
        assert_eq!(verdict(&small, Caller::Background), Verdict::Go);
        let at = Pool { remaining: 30, ..small };
        assert!(matches!(verdict(&at, Caller::Background), Verdict::Wait { .. }));
    }

    #[test]
    fn a_line_says_the_result_first_then_what_is_left_and_when_it_resets() {
        // 1_797_002_411 is 15:20:11 UTC; 500 seconds before it
        let now = 1_797_002_411 - 500;
        assert_eq!(
            line(&pool(3519), Caller::Background, now),
            "ok: rest 3519 of 5000 left, resets 15:20 UTC (in 9 min)"
        );
        assert_eq!(
            line(&pool(900), Caller::Background, now),
            "wait: rest 900 of 5000 left; the last 1500 are kept for runs under the owner's key; resets 15:20 UTC (in 9 min)"
        );
        assert_eq!(
            line(&pool(900), Caller::KeyRun, now),
            "ok: rest 900 of 5000 left, resets 15:20 UTC (in 9 min)"
        );
        assert_eq!(
            line(&pool(0), Caller::KeyRun, now),
            "wait: rest 0 of 5000 left, resets 15:20 UTC (in 9 min)"
        );
    }
}
