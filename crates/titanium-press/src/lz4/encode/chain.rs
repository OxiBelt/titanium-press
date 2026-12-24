//! Hash chains over the last 64 KiB, and levels 3 to 9, which search them
//! where a longer match could pay.

use alloc::boxed::Box;
use alloc::vec;

use super::HISTORY_LEN;
use super::sequence::u32_at;
use crate::lz4::block::MAX_DISTANCE;

const HASH_BITS: u32 = 15;
/// More than any distance.
const NONE: usize = MAX_DISTANCE + 1;

/// The positions with the same hash of 4 bytes, from each one to the one
/// before. Positions count from the start of the window.
#[derive(Clone)]
pub(super) struct Chains {
    /// The last position with each hash, plus [`NONE`]; 0 if there is none.
    heads: Box<[u32]>,
    /// How far back the next position in the chain is, for each of the last
    /// 64 KiB; 0 if there is none that a match could reach.
    links: Box<[u16]>,
    /// The first position that is not in the chains.
    next: usize,
}

#[inline(always)]
fn hash(bytes: u32) -> usize {
    (bytes.wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
}

impl Chains {
    pub(super) fn new() -> Self {
        Self {
            heads: vec![0; 1 << HASH_BITS].into_boxed_slice(),
            links: vec![0; HISTORY_LEN].into_boxed_slice(),
            next: 0,
        }
    }

    pub(super) fn restart(&mut self) {
        self.heads.fill(0);
        self.next = 0;
    }

    /// Adds the positions before `to`, each of which has 4 bytes.
    #[inline]
    pub(super) fn insert(&mut self, window: &[u8], to: usize) {
        for at in self.next..to {
            let head = &mut self.heads[hash(u32_at(window, at))];
            // Without a position before, this is too far.
            let link = at + NONE - *head as usize;
            self.links[at % HISTORY_LEN] = if link < NONE { link as u16 } else { 0 };
            *head = (at + NONE) as u32;
        }
        self.next = self.next.max(to);
    }

    /// The last position in the chains with the hash of these 4 bytes.
    #[inline(always)]
    pub(super) fn last(&self, bytes: u32) -> Option<usize> {
        (self.heads[hash(bytes)] as usize).checked_sub(NONE)
    }

    /// The one before `at` with the same hash. `at` is in the chains and one
    /// of the last 64 KiB there.
    #[inline(always)]
    pub(super) fn before(&self, at: usize) -> Option<usize> {
        match self.links[at % HISTORY_LEN] {
            0 => None,
            link => Some(at - usize::from(link)),
        }
    }
}
