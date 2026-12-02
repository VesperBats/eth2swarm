//! The tip index's grid (`docs/address-index.md`, *Tip index (unfinalized blocks)*): tip
//! slices of `2^L` blocks for tip levels `0 ≤ L ≤ 6`, aligned on single blocks and named by
//! the hash of their last block. Which slices end at a block, which pieces cover a tip range,
//! and which piece ends a block's anchor lists.

// The importer (`addr-tip`, part 2 of feature/tip-index) and the reader use the rest.
#![cfg_attr(not(test), allow(dead_code))]

use anyhow::{Result, ensure};

use super::layout::{TIP_LEVEL_MAX, UNIT_BLOCKS};

/// The highest block number the format holds (its entries store block numbers as u32).
pub const MAX_BLOCK: u64 = u32::MAX as u64;

/// A tip slice by position: its level and its last block. On Swarm it is named by that
/// block's hash ([`super::layout::tip_slice_id`]).
pub type TipPiece = (u8, u64);

/// First block of the tip piece `(level, last)`; refuses a piece the grid does not have (a
/// level above 6, a last block off the level's alignment or beyond the format's u32 blocks).
pub fn piece_first(piece: TipPiece) -> Result<u64> {
    let (level, last) = piece;
    ensure!(
        level <= TIP_LEVEL_MAX,
        "tip level {level} above {TIP_LEVEL_MAX}"
    );
    ensure!(
        last <= MAX_BLOCK,
        "tip slice ends at block {last}, beyond the format's u32 block numbers"
    );
    ensure!(
        (last + 1).is_multiple_of(1 << level),
        "a level-{level} tip slice cannot end at block {last}"
    );
    Ok(last + 1 - (1 << level))
}

/// The grid index of the tip piece `(level, last)`: what its `SliceRecord` states.
pub fn piece_index(piece: TipPiece) -> Result<u32> {
    Ok(u32::try_from(piece.1 >> piece.0)?)
}

/// The tip levels of the slices that end at block `b`, largest first: every `L ≤ 6` with
/// `(b + 1) mod 2^L = 0`. Level 0 is always one of them.
pub fn levels_ending_at(b: u64) -> Vec<u8> {
    let top = (b.trailing_ones() as u8).min(TIP_LEVEL_MAX);
    (0..=top).rev().collect()
}

/// The pieces that cover blocks `[start, t]`, oldest first: every whole unit as a level-6
/// piece, then one piece for each set bit of the rest, highest first. `start` is a unit
/// boundary (a finalized head's `N·U`); empty if `t + 1 == start`.
pub fn cover(start: u64, t: u64) -> Result<Vec<TipPiece>> {
    ensure!(
        start.is_multiple_of(UNIT_BLOCKS),
        "a tip covers from a unit boundary, not from block {start}"
    );
    ensure!(
        t <= MAX_BLOCK,
        "tip up to block {t}, beyond the format's u32 block numbers"
    );
    ensure!(t + 1 >= start, "tip range {start}..={t}");
    let mut pieces = Vec::new();
    let mut next = start;
    while next + UNIT_BLOCKS <= t + 1 {
        pieces.push((TIP_LEVEL_MAX, next + UNIT_BLOCKS - 1));
        next += UNIT_BLOCKS;
    }
    let rest = t + 1 - next;
    for l in (0..TIP_LEVEL_MAX).rev() {
        if rest & (1 << l) != 0 {
            pieces.push((l, next + (1 << l) - 1));
            next += 1 << l;
        }
    }
    debug_assert_eq!(next, t + 1);
    Ok(pieces)
}

/// The last blocks of the pieces that cover `[U·⌊b/U⌋, b]`, largest first, `b` excluded:
/// the piece ends block `b`'s anchor names by hash.
pub fn anchor_piece_ends(b: u64) -> Result<Vec<u64>> {
    let pieces = cover(b - b % UNIT_BLOCKS, b)?;
    Ok(pieces[..pieces.len() - 1].iter().map(|p| p.1).collect())
}

/// The last block of the unit before block `b`'s, whose hash `b`'s anchor carries; `None` in
/// the first unit.
pub fn unit_end_before(b: u64) -> Option<u64> {
    (b - b % UNIT_BLOCKS).checked_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_ending_at_follow_the_trailing_ones() {
        assert_eq!(levels_ending_at(0), [0]);
        assert_eq!(levels_ending_at(1), [1, 0]);
        assert_eq!(levels_ending_at(6), [0]);
        assert_eq!(levels_ending_at(7), [3, 2, 1, 0]);
        assert_eq!(levels_ending_at(6499), [2, 1, 0]);
        assert_eq!(levels_ending_at(63), [6, 5, 4, 3, 2, 1, 0]);
        assert_eq!(levels_ending_at(u64::MAX), [6, 5, 4, 3, 2, 1, 0]);
        // Level 6 is the cap: block 127 ends a 128-block range, but no level-7 slice.
        assert_eq!(levels_ending_at(127), [6, 5, 4, 3, 2, 1, 0]);
    }

    #[test]
    fn piece_first_refuses_what_the_grid_does_not_have() {
        assert_eq!(piece_first((2, 6499)).unwrap(), 6496);
        assert_eq!(piece_first((0, 0)).unwrap(), 0);
        assert_eq!(piece_first((6, MAX_BLOCK)).unwrap(), MAX_BLOCK - 63);
        // Unaligned (underflow at block 0), above level 6, beyond u32.
        for bad in [
            (1, 0),
            (2, 6500),
            (7, 127),
            (0, MAX_BLOCK + 1),
            (63, u64::MAX),
        ] {
            assert!(piece_first(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn cover_is_whole_units_then_the_bits_of_the_rest() {
        assert_eq!(cover(6400, 6399).unwrap(), []);
        assert_eq!(cover(6400, 6400).unwrap(), [(0, 6400)]);
        // The example of the review: N·U = 6400, t = 6499.
        assert_eq!(
            cover(6400, 6499).unwrap(),
            [(6, 6463), (5, 6495), (2, 6499)]
        );
        assert_eq!(cover(0, 63).unwrap(), [(6, 63)]);
        assert_eq!(
            cover(0, 190).unwrap(),
            [
                (6, 63),
                (6, 127),
                (5, 159),
                (4, 175),
                (3, 183),
                (2, 187),
                (1, 189),
                (0, 190)
            ]
        );
        assert!(cover(6401, 6500).is_err());
        assert!(cover(6400, 6398).is_err());
        // Beyond the format's block numbers, without overflowing.
        assert!(cover(0, u64::MAX).is_err());
        assert!(cover(MAX_BLOCK + 1, MAX_BLOCK + 64).is_err());
        assert!(anchor_piece_ends(u64::MAX).is_err());
        assert!(anchor_piece_ends(MAX_BLOCK).is_ok());
    }

    #[test]
    fn every_piece_is_aligned_and_the_pieces_are_contiguous() {
        for start in [0, 64, 6400] {
            for len in 0..300u64 {
                let Some(t) = (start + len).checked_sub(1) else {
                    continue;
                };
                let pieces = cover(start, t).unwrap();
                let mut next = start;
                for p in &pieces {
                    assert!(p.0 <= TIP_LEVEL_MAX);
                    assert!((p.1 + 1).is_multiple_of(1 << p.0), "{p:?} is aligned");
                    assert_eq!(piece_first(*p).unwrap(), next);
                    next = p.1 + 1;
                }
                assert_eq!(next, start + len);
                // At most the whole units plus six smaller pieces.
                assert!(pieces.len() as u64 <= len / UNIT_BLOCKS + 6);
            }
        }
    }

    #[test]
    fn anchors_name_the_piece_ends_before_their_block() {
        assert_eq!(anchor_piece_ends(6400).unwrap(), Vec::<u64>::new());
        assert_eq!(anchor_piece_ends(6463).unwrap(), Vec::<u64>::new());
        // Block 6499 is in the unit from 6464: 36 blocks, pieces ending at 6495 and 6499.
        assert_eq!(anchor_piece_ends(6499).unwrap(), [6495]);
        assert_eq!(anchor_piece_ends(6402).unwrap(), [6401]);
        assert_eq!(
            anchor_piece_ends(6462).unwrap(),
            [6431, 6447, 6455, 6459, 6461]
        );
        assert_eq!(unit_end_before(6400), Some(6399));
        assert_eq!(unit_end_before(63), None);
        // A level-6 piece ends where a unit ends: its own anchor names nothing below it, and
        // the anchor after it names it as the unit end.
        assert_eq!(unit_end_before(6464), Some(6463));
    }

    #[test]
    fn indices_of_pieces() {
        assert_eq!(piece_index((0, 26_000_000)).unwrap(), 26_000_000);
        assert_eq!(piece_index((6, 6463)).unwrap(), 100);
        assert!(piece_index((0, 1 << 33)).is_err());
    }
}
