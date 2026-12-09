//! Shelf life: a slice is `Fresh` until it is `stale_after` old, then `Stale` (default 7 days,
//! overridable). A slice's clock starts when it is first sliced: its `baked` time, stamped into
//! cake.lock by `cake ice` and kept across re-slicing (`lock::stamp`). The fridge's clock does not
//! run; its `[fridge] since` date only drives the 90-day "still want this?" review. This computes
//! the For-you list and that review; nothing here deletes anything.

use anyhow::{Result, bail};

/// 7 days, in seconds.
pub const DEFAULT_STALE_AFTER: u64 = 7 * 24 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shelf {
    Fresh,
    Stale,
}

/// `age_secs` old against a `stale_after_secs` threshold: stale from the threshold on.
pub fn classify(age_secs: u64, stale_after_secs: u64) -> Shelf {
    if age_secs >= stale_after_secs {
        Shelf::Stale
    } else {
        Shelf::Fresh
    }
}

/// An age like `45s`, `90m`, `36h`, `7d`, `2w`, in seconds. Whole numbers and one unit only.
pub fn parse_age(s: &str) -> Result<u64> {
    let Some(unit) = s.chars().last() else {
        bail!("an age is a whole number and a unit (s, m, h, d, w), got an empty string");
    };
    let mult: u64 = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 24 * 3600,
        'w' => 7 * 24 * 3600,
        _ => bail!("an age is a whole number and a unit (s, m, h, d, w), got {s:?}"),
    };
    let digits = &s[..s.len() - 1];
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        bail!("an age is a whole number and a unit (s, m, h, d, w), got {s:?}");
    }
    Ok(digits.parse::<u64>()? * mult)
}

// ---------------------------------------------------------------------------------------------
// the clock per slice, the For-you list, the fridge clock

use serde::Serialize;

const DAY: u64 = 24 * 3600;

/// How long a fridged slice is kept quietly before it is asked about: 90 days.
pub const FRIDGE_STILL_WANT_AFTER: u64 = 90 * DAY;

/// What the shelf life of one slice is computed from. Times are unix seconds.
#[derive(Debug, Clone)]
pub struct Clock {
    pub slice: String,
    /// When the slice was first sliced (carried in cake.lock across re-slicing).
    pub baked: Option<u64>,
    /// This slice's threshold (the plan's default, or its own override).
    pub stale_after: u64,
    /// The PR number, when one is known.
    pub pr: Option<u64>,
}

/// One entry on Bobby's For-you list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ForYou {
    pub slice: String,
    pub age_days: u64,
    pub pr: Option<u64>,
    pub choices: [&'static str; 3],
    /// "slice X, 9 days, PR #n waiting on review"
    pub line: String,
}

/// The stale slices, oldest first. Nothing here changes or deletes a slice. A slice whose age is
/// unknown is never listed (an age is not guessed).
pub fn foryou(clocks: &[Clock], now: u64) -> Vec<ForYou> {
    let mut out: Vec<(u64, ForYou)> = clocks
        .iter()
        .filter_map(|c| {
            let age = now.saturating_sub(c.baked?);
            (classify(age, c.stale_after) == Shelf::Stale).then(|| {
                let days = age / DAY;
                let pr =
                    c.pr.map(|n| format!(", PR #{n} waiting on review"))
                        .unwrap_or_default();
                (
                    age,
                    ForYou {
                        slice: c.slice.clone(),
                        age_days: days,
                        pr: c.pr,
                        choices: ["land", "fridge", "toss"],
                        line: format!("slice {}, {days} days{pr}", c.slice),
                    },
                )
            })
        })
        .collect();
    out.sort_by_key(|a| std::cmp::Reverse(a.0));
    out.into_iter().map(|(_, f)| f).collect()
}

/// The fridge, reviewed: how long things have been in it, and whether to ask again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FridgeReview {
    pub age_days: u64,
    /// 90 days or more in the fridge: "still want this?"
    pub still_want: bool,
}

/// `since` is when the fridge was last filled on purpose (unix seconds); the clock of a fridged
/// slice does not run, only this review does. `None` = unknown, say nothing.
pub fn fridge_review(since: Option<u64>, now: u64) -> Option<FridgeReview> {
    let age = now.saturating_sub(since?);
    Some(FridgeReview {
        age_days: age / DAY,
        still_want: age >= FRIDGE_STILL_WANT_AFTER,
    })
}

/// `YYYY-MM-DD` as unix seconds at 00:00 UTC.
pub fn parse_date(s: &str) -> Result<u64> {
    let bad = || anyhow::anyhow!("a date is YYYY-MM-DD, got {s:?}");
    let parts: Vec<&str> = s.split('-').collect();
    let [y, m, d] = parts[..] else {
        return Err(bad());
    };
    if y.len() != 4 || m.len() != 2 || d.len() != 2 {
        return Err(bad());
    }
    let (y, m, d): (i64, i64, i64) = (
        y.parse().map_err(|_| bad())?,
        m.parse().map_err(|_| bad())?,
        d.parse().map_err(|_| bad())?,
    );
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let dim = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if !(1..=12).contains(&m) || d < 1 || d > dim[(m - 1) as usize] {
        return Err(bad());
    }
    // days from civil (H. Hinnant)
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days).map(|d| d * DAY).map_err(|_| bad())
}

// ---------------------------------------------------------------------------------------------
// the report `cake show` prints

use crate::cut::Cut;
use crate::lock::Lock;

/// One slice's place on the shelf.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OwnerShelf {
    pub owner: String,
    pub age_days: Option<u64>,
    /// `fresh`, `stale` or `unknown` (no baked time yet: never guessed)
    pub state: &'static str,
    pub stale_after_days: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FridgeInfo {
    pub why: Option<String>,
    pub since: Option<String>,
    pub review: Option<FridgeReview>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub owners: Vec<OwnerShelf>,
    pub foryou: Vec<ForYou>,
    pub fridge: Option<FridgeInfo>,
}

/// The shelf: every slice fresh or stale by age (from the lock's `baked` times), the For-you list,
/// and the fridge with its review. Nothing is changed.
pub fn report(cut: &Cut, lock: Option<&Lock>, now: u64) -> Result<Report> {
    let default = match cut.meta.stale_after.as_deref() {
        Some(s) => parse_age(s)?,
        None => DEFAULT_STALE_AFTER,
    };
    let mut owners = Vec::new();
    let mut clocks = Vec::new();
    for s in &cut.slices {
        let stale_after = match s.stale_after.as_deref() {
            Some(a) => parse_age(a)?,
            None => default,
        };
        let baked = lock
            .and_then(|l| l.steps.iter().find(|x| x.owner == s.id))
            .and_then(|x| x.baked);
        let age = baked.map(|b| now.saturating_sub(b));
        owners.push(OwnerShelf {
            owner: s.id.clone(),
            age_days: age.map(|a| a / DAY),
            state: match age {
                None => "unknown",
                Some(a) if classify(a, stale_after) == Shelf::Stale => "stale",
                Some(_) => "fresh",
            },
            stale_after_days: stale_after / DAY,
        });
        clocks.push(Clock {
            slice: s.id.clone(),
            baked,
            stale_after,
            pr: None,
        });
    }
    let since = cut.fridge.since.as_deref().map(parse_date).transpose()?;
    Ok(Report {
        owners,
        foryou: foryou(&clocks, now),
        fridge: Some(FridgeInfo {
            why: cut.fridge.why.clone(),
            since: cut.fridge.since.clone(),
            review: fridge_review(since, now),
        }),
    })
}
