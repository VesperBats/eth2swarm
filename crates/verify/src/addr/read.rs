//! What a reader of addr1 or tx1 checks of a head update before it uses it: the two indexes
//! share the head format (`docs/address-index.md`, "Identifiers").

use anyhow::{Result, ensure};

use super::layout::HeadRecord;

/// Head update `n` of an index whose origin is `origin`: it announces `N0 + n` units and the
/// origin's start.
pub fn head(origin: &HeadRecord, n: u64, payload: &[u8]) -> Result<HeadRecord> {
    let head = HeadRecord::decode(payload)?;
    ensure!(
        Some(head.units) == origin.units.checked_add(n),
        "head update {n} announces {} units, expected {} + {n}",
        head.units,
        origin.units
    );
    ensure!(
        head.first_unit == origin.first_unit,
        "head update {n} starts at block {}, the origin at {}",
        head.first_block(),
        origin.first_block()
    );
    Ok(head)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::B256;

    fn origin() -> HeadRecord {
        HeadRecord {
            first_unit: 5,
            units: 13,
            last_block_hash: B256::ZERO,
            last_block_timestamp: 0,
            pending: vec![],
        }
    }

    #[test]
    fn a_head_announces_n0_plus_n_units_from_the_origin_s_start() {
        let o = origin();
        let h = HeadRecord {
            units: 15,
            ..o.clone()
        };
        assert_eq!(head(&o, 2, &h.encode()).unwrap(), h);
        assert!(head(&o, 1, &h.encode()).is_err());
        let moved = HeadRecord {
            first_unit: 6,
            ..h.clone()
        };
        assert!(head(&o, 2, &moved.encode()).is_err());
        assert!(head(&o, u64::MAX, &h.encode()).is_err());
    }
}
