//! The order of the stars by the text.
//!
//! An element of the list of stars has a key in the high 44 bits and the
//! number of the star in the low 20, so that sorting the elements sorts the
//! stars by their keys. Stars with equal keys form a *group*. Their keys are
//! not needed any more then, and two of them describe the group: that of its
//! first star becomes the number of bits that all have in common, the
//! *depth*, and that of the second one the number of stars.

use alloc::vec::Vec;

use super::keys::{Coded, MAX_LEN};
use super::{POS_BITS, POS_MASK};

/// The bits of the text in a key.
const KEY_BITS: u32 = u64::BITS - POS_BITS;
/// The most bits that choose the bucket of a star.
const BUCKET_BITS: u32 = 16;

/// The number of a star.
#[inline(always)]
pub(super) fn number(star: u64) -> usize {
    (star & POS_MASK) as usize
}

/// The key of a star, unless it is one of the text: a place or a length.
#[inline(always)]
pub(super) fn key(star: u64) -> usize {
    (star >> POS_BITS) as usize
}

/// The star with another key.
#[inline(always)]
pub(super) fn with_key(star: u64, key: usize) -> u64 {
    (key as u64) << POS_BITS | star & POS_MASK
}

/// Fills `stars` with the numbers of the stars in the order of their first
/// bits, and `groups` with the starts of the groups. The result is the
/// number of the stars in these.
pub(super) fn sort(
    stars: &mut [u64],
    coded: &Coded<'_>,
    buckets: &mut Vec<u32>,
    groups: &mut Vec<u32>,
) -> usize {
    // The first bits choose a bucket, the next ones are the key.
    let bits = stars.len().ilog2().clamp(1, BUCKET_BITS);
    let bucket = |first: u64| (first >> (u64::BITS - bits)) as usize;
    buckets.clear();
    buckets.resize(1 << bits, 0);
    for &spot in coded.spots {
        buckets[bucket(coded.first(spot))] += 1;
    }
    let mut start = 0;
    for size in buckets.iter_mut() {
        start += core::mem::replace(size, start);
    }
    for (number, &spot) in (0..).zip(coded.spots) {
        let first = coded.first(spot);
        let slot = &mut buckets[bucket(first)];
        stars[*slot as usize] = (first << bits) & !POS_MASK | number;
        *slot += 1;
    }
    groups.clear();
    let mut equal = 0;
    let mut start = 0;
    for &end in buckets.iter() {
        let end = end as usize;
        if end - start > 1 {
            stars[start..end].sort_unstable();
            equal += split(stars, start, end, (bits + KEY_BITS) as usize, groups);
        }
        start = end;
    }
    equal
}

/// Adds the groups of the stars from `start` to `end` to `groups`, and
/// returns the number of the stars in them. A key of the text may have more
/// bits than a `usize`.
#[inline]
fn split(
    stars: &mut [u64],
    start: usize,
    end: usize,
    depth: usize,
    groups: &mut Vec<u32>,
) -> usize {
    let mut equal = 0;
    let mut start = start;
    while start < end {
        let this = stars[start] >> POS_BITS;
        let mut next = start + 1;
        while next < end && stars[next] >> POS_BITS == this {
            next += 1;
        }
        let len = next - start;
        if len > 1 {
            stars[start] = with_key(stars[start], depth);
            stars[start + 1] = with_key(stars[start + 1], len);
            groups.push(start as u32);
            equal += len;
        }
        start = next;
    }
    equal
}

/// Sorts the `groups` by more of the text until each group that is left has
/// at least the depth `least` and two later stars in sight. These go to
/// `open`.
///
/// Every sort looks at 44 bits or more, so a star is sorted for at most
/// `least` bits and the bits up to its third later star: if that one is in
/// the common bits, all stars of the group have the first two of them.
///
/// The result is the sum of the lengths of all groups that were sorted.
pub(super) fn refine(
    stars: &mut [u64],
    coded: &Coded<'_>,
    groups: &mut Vec<u32>,
    open: &mut Vec<u32>,
    least: usize,
) -> usize {
    let mut work = 0;
    open.clear();
    while let Some(group) = groups.pop() {
        let start = group as usize;
        let depth = key(stars[start]);
        if depth >= coded.end {
            // These rotations are equal in all bits.
            continue;
        }
        if depth >= least && two_in_sight(coded, number(stars[start]), depth) {
            open.push(group);
            continue;
        }
        let len = key(stars[start + 1]);
        work += len;
        if len == 2 {
            let [x, y] = [0, 1]
                .map(|i| coded.ahead(number(stars[start + i]), depth) >> (u64::BITS - Coded::WORD));
            if x == y {
                stars[start] = with_key(stars[start], depth + Coded::WORD as usize);
                groups.push(group);
            } else if x > y {
                stars.swap(start, start + 1);
            }
            continue;
        }
        let end = start + len;
        for star in &mut stars[start..end] {
            *star = coded.ahead(number(*star), depth) & !POS_MASK | *star & POS_MASK;
        }
        stars[start..end].sort_unstable();
        split(stars, start, end, depth + KEY_BITS as usize, groups);
    }
    work
}

/// Whether two later stars begin in the first `depth` bits of a star, with
/// the whole codes of their first bytes.
fn two_in_sight(coded: &Coded<'_>, star: usize, depth: usize) -> bool {
    coded.spots.len() > 2 && coded.distance(star, 2) + MAX_LEN as usize <= depth
}
