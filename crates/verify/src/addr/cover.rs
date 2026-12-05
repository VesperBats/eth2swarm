//! Which slices cover the chain (`docs/address-index.md`, "Slices and covers"), and which
//! bucket of a slice holds a hash: shared by addr1 and tx1, without I/O.

use std::ops::Range;

use alloy_primitives::B256;

use super::layout::L_MAX;

/// A slice `(level, index)`: units `[index·2^level, (index+1)·2^level)`.
pub type SliceId = (u8, u32);

/// Units covered by a slice.
pub fn units(slice: SliceId) -> Range<u64> {
    let (level, index) = slice;
    (index as u64) << level..(index as u64 + 1) << level
}

/// Units slice `slice` holds in an index that starts at unit `first_unit`: its own units from
/// the index's start on. Empty for a slice that ends at or before the start: it does not exist
/// in that index.
pub fn held(slice: SliceId, first_unit: u64) -> Range<u64> {
    let r = units(slice);
    r.start.max(first_unit).min(r.end)..r.end
}

/// The size of what `slice` holds in an index from unit `first_unit`, as a level: the
/// smallest `L` with `2^L` units at least [`held`]'s. The slice's own level from genesis, less
/// for the slice a later start falls into. What building it costs grows with this.
pub fn held_level(slice: SliceId, first_unit: u64) -> u8 {
    held(slice, first_unit)
        .count()
        .next_power_of_two()
        .trailing_zeros() as u8
}

/// The cover of `[0, n)` units, oldest first.
pub fn cover(n: u64) -> Vec<SliceId> {
    cover_with(n, L_MAX)
}

/// [`cover`] with a cap of `l_max`; for tests of the cap with a small one.
#[doc(hidden)]
pub fn cover_with(n: u64, l_max: u8) -> Vec<SliceId> {
    let mut out: Vec<SliceId> = (0..n >> l_max).map(|j| (l_max, j as u32)).collect();
    let mut start = (n >> l_max) << l_max;
    for level in (0..l_max).rev() {
        if n & (1 << level) != 0 {
            out.push((level, (start >> level) as u32));
            start += 1 << level;
        }
    }
    out
}

/// The one slice the importer writes when unit `n − 1` completes (`n ≥ 1`).
pub fn new_slice(n: u64) -> SliceId {
    new_slice_with(n, L_MAX)
}

/// [`new_slice`] with a cap of `l_max`; for tests of the cap with a small one.
#[doc(hidden)]
pub fn new_slice_with(n: u64, l_max: u8) -> SliceId {
    assert!(n >= 1, "no slice before the first unit");
    let level = (n.trailing_zeros() as u8).min(l_max);
    (level, ((n >> level) - 1) as u32)
}

/// The slices a deferred merge `(level, index)` replaces while it is pending: the cover of its
/// units but the last, then the last unit's level-0 slice.
pub fn expansion(slice: SliceId) -> Vec<SliceId> {
    let level = slice.0;
    if level == 0 {
        return vec![slice];
    }
    let r = units(slice);
    let mut out = Vec::with_capacity(level as usize + 1);
    // The cover of all units but the last (2^(level−1) + … + 1 = 2^level − 1 units) …
    let mut start = r.start;
    for l in (0..level).rev() {
        out.push((l, (start >> l) as u32));
        start += 1 << l;
    }
    debug_assert_eq!(start, r.end - 1);
    // … then the last unit's level-0 slice.
    out.push((0, start as u32));
    out
}

/// What a client reads for a head with `n` units and the deferred merges `pending`: the
/// cover of `[0, n)`, with every pending slice replaced by its expansion, recursively (an
/// expansion can contain a merge that is still pending itself). Oldest first.
pub fn resolve(n: u64, pending: &[SliceId]) -> Vec<SliceId> {
    fn push(out: &mut Vec<SliceId>, s: SliceId, pending: &[SliceId]) {
        if s.0 > 0 && pending.contains(&s) {
            for e in expansion(s) {
                push(out, e, pending);
            }
        } else {
            out.push(s);
        }
    }
    let mut out = Vec::new();
    for s in cover(n) {
        push(&mut out, s, pending);
    }
    out
}

/// What a client that has read everything up to unit `m` still has to read for a head with
/// `n` units and the deferred merges `pending`: the slices of [`resolve`] that end after unit
/// `m`. A slice that starts before `m` is read whole; its entries before `m` are not new.
///
/// For an index that starts at unit `S`, `resolve_after(S, …)` is what a client reads: the
/// slices of the cover that end at or before `S` do not exist.
pub fn resolve_after(m: u64, n: u64, pending: &[SliceId]) -> Vec<SliceId> {
    resolve(n, pending)
        .into_iter()
        .filter(|s| units(*s).end > m)
        .collect()
}

/// Bucket of a hash among `buckets` (multiply-shift).
pub fn bucket_of(h: &B256, buckets: u32) -> u32 {
    bucket_of_prefix(u32::from_be_bytes(h[..4].try_into().unwrap()), buckets)
}

/// Bucket of an address whose hash starts with `prefix` (`h[0..4]` big-endian), among
/// `buckets`: what the streaming builder computes from its sort items.
pub fn bucket_of_prefix(prefix: u32, buckets: u32) -> u32 {
    ((prefix as u64 * buckets as u64) >> 32) as u32
}

pub fn fingerprint(h: &B256) -> [u8; 8] {
    h[4..12].try_into().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addr::layout::UNIT_BLOCKS;
    use std::collections::BTreeSet;

    #[test]
    fn cover_examples() {
        assert_eq!(cover_with(13, 16), vec![(3, 0), (2, 2), (0, 12)]);
        assert_eq!(new_slice(13), (0, 12));
        assert_eq!(new_slice(16), (4, 0));
        // Capped at the top level: unit 2^20 completes a top-level slice, not a level-20 one.
        assert_eq!(new_slice(1 << 20), (L_MAX, 15));
        assert!(cover(0).is_empty());
        // Mainnet at block 26,428,827: 6 top-level slices and 7 lower ones.
        let n = 26_428_827 / UNIT_BLOCKS;
        assert_eq!(n, 412_950);
        let c = cover(n);
        assert_eq!(c.iter().filter(|s| s.0 == L_MAX).count(), 6);
        assert_eq!(c.len(), 13);
    }

    /// The invariants the doc relies on, for every `n` over three top-level slices of a small
    /// `l_max` (so the cap is exercised).
    #[test]
    fn cover_invariants() {
        let l_max = 5;
        for n in 1..(3u64 << l_max) + 5 {
            let c = cover_with(n, l_max);
            // A partition of [0, n), oldest first.
            let mut next = 0;
            for s in &c {
                assert_eq!(units(*s).start, next, "n={n}: {c:?}");
                next = units(*s).end;
            }
            assert_eq!(next, n);
            // Below the cap every index is even.
            assert!(
                c.iter().all(|s| s.0 == l_max || s.1 % 2 == 0),
                "n={n}: {c:?}"
            );
            // Exactly one new slice per unit.
            let prev: BTreeSet<_> = cover_with(n - 1, l_max).into_iter().collect();
            let now: BTreeSet<_> = c.iter().copied().collect();
            let added: Vec<_> = now.difference(&prev).copied().collect();
            assert_eq!(added, vec![new_slice_with(n, l_max)], "n={n}");
            // The slices it replaces are exactly the previous cover's slices in its range.
            let new = new_slice_with(n, l_max);
            let replaced: Vec<_> = prev.difference(&now).copied().collect();
            assert!(replaced.iter().all(|s| {
                let (u, r) = (units(*s), units(new));
                r.start <= u.start && u.end <= r.end
            }));
        }
    }

    #[test]
    fn expansion_uses_existing_slices() {
        // A deferred (3, 2) = units 16..24: (2, 4), (1, 10), (0, 22), then (0, 23).
        assert_eq!(expansion((3, 2)), vec![(2, 4), (1, 10), (0, 22), (0, 23)]);
        for slice in [(1u8, 4u32), (4, 2), (16, 6)] {
            let e = expansion(slice);
            assert_eq!(e.len(), slice.0 as usize + 1);
            let n = units(slice).end;
            // All but the last were in the cover just before the merge's unit completed.
            let before: BTreeSet<_> = cover(n - 1).into_iter().collect();
            assert!(
                e[..e.len() - 1].iter().all(|s| before.contains(s)),
                "{slice:?}"
            );
            assert_eq!(*e.last().unwrap(), (0, (n - 1) as u32));
            assert_eq!(units(e[0]).start, units(slice).start);
        }
    }

    #[test]
    fn incremental() {
        // Up to unit 12 read; the cover of 13 has only (0, 12) after it.
        assert_eq!(resolve_after(12, 13, &[]), vec![(0, 12)]);
        // Read up to unit 13; at 16 the cover is one slice, re-read whole.
        assert_eq!(resolve_after(13, 16, &[]), vec![(4, 0)]);
        // With (4, 0) pending, only the parts of its expansion after unit 13 are read.
        assert_eq!(
            resolve_after(13, 16, &[(4, 0)]),
            vec![(1, 6), (0, 14), (0, 15)]
        );
    }
}
