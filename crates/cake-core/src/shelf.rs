//! Shelf life: a slice is `Fresh` until it is `stale_after` old, then `Stale` (default 7 days,
//! overridable). This is only the arithmetic. What starts a slice's clock, where it is stored and
//! what "the fridge stops the clock" freezes are waiting on the addendum; nothing here decides them,
//! and nothing here deletes anything.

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
