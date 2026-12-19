//! The one chitin ledger cake takes a block sign from (chitin#273).
//!
//! chitin#273 parses every cake block kind (cake-land, cake-box-push, cake-pr-open), binds one
//! sign to one kind and spends every instance in one ledger, which its verify and consume
//! answers name as `"ledger": "instances/v1"`. An older chitin reads a block as prose, takes an
//! expired sign and keeps a ledger per verifier, so cake refuses any answer that does not name
//! this ledger: a missing field, `null`, another value. It never falls back to the old ledger.
//!
//! This is the one check every cake executor of a block sign calls (cake land, cake box push,
//! cake pr open), on chitin's read-only verify and on its spend alike.

/// The ledger name chitin#273 writes into every verify and consume answer.
pub const LEDGER: &str = "instances/v1";

/// Refuses unless chitin's answer named [`LEDGER`]. `which` says which answer it was, for
/// example "read-only verify" or "spend", so the refusal says where it stopped.
pub fn require(ledger: Option<&str>, which: &str) -> anyhow::Result<()> {
    match ledger {
        Some(LEDGER) => Ok(()),
        Some(other) => anyhow::bail!(
            "chitin's {which} names the ledger {other:?}, not {LEDGER:?} (chitin#273); cake takes a block sign from no other ledger"
        ),
        None => anyhow::bail!(
            "chitin's {which} names no ledger, so it is older than chitin#273 ({LEDGER:?}); cake takes a block sign from no other ledger"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_instances_ledger_is_taken() {
        assert!(require(Some("instances/v1"), "spend").is_ok());
        for bad in [None, Some(""), Some("instances/v2"), Some("v0"), Some(" instances/v1")] {
            let e = require(bad, "spend").unwrap_err().to_string();
            assert!(e.contains("chitin's spend"), "{e}");
        }
    }
}
