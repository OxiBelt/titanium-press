//! What the parse of a segment knows about distances and prices.

use super::command::SHORT_CODES;

/// The last four distances of the commands of a segment, the latest first.
/// 0 stands for one that is not known: what came before the segment does
/// not count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Recent([u32; 4]);

impl Recent {
    /// What is known at the start of the segment at `position` of a stream:
    /// nothing, except at the start of the stream (RFC 7932 section 4).
    pub(super) fn new(position: u64) -> Self {
        if position == 0 {
            Self([4, 11, 15, 16])
        } else {
            Self([0; 4])
        }
    }

    /// What the short codes say to add to the last distance, from code 4
    /// on, and to the one before it, from code 10 on.
    const NEAR: [i32; 6] = [-1, 1, -2, 2, -3, 3];

    /// The distance of a short code. 0 or a huge one if it has none.
    #[inline(always)]
    pub(super) fn distance(self, code: usize) -> u32 {
        let (known, add) = match code {
            0..4 => (self.0[code % 4], 0),
            4..10 => (self.0[0], Self::NEAR[(code - 4) % 6]),
            _ => (self.0[1], Self::NEAR[(code - 10) % 6]),
        };
        if known == 0 {
            0
        } else {
            known.wrapping_add_signed(add)
        }
    }

    /// The distances of the first `N` short codes.
    #[inline(always)]
    pub(super) fn distances<const N: usize>(self) -> [u32; N] {
        core::array::from_fn(|code| self.distance(code))
    }

    /// The code of a distance: a short one if there is one.
    #[inline(always)]
    pub(super) fn code(self, distance: u32) -> u32 {
        // The codes of -3 to 3 in a digit each. Without a change it is one
        // of the first codes.
        const LAST: u32 = 0x975_0468;
        const SECOND: u32 = 0xfdb_1ace;
        let [last, second, third, fourth] = self.0;
        let near = |known: u32| distance.wrapping_add(3).wrapping_sub(known);
        if distance == last {
            0
        } else if distance == second {
            1
        } else if last != 0 && near(last) < 7 {
            LAST >> (4 * near(last)) & 15
        } else if second != 0 && near(second) < 7 {
            SECOND >> (4 * near(second)) & 15
        } else if distance == third {
            2
        } else if distance == fourth {
            3
        } else {
            distance + SHORT_CODES - 1
        }
    }

    /// Notes the distance of a command, unless it was the last one again.
    #[inline(always)]
    pub(super) fn push(&mut self, distance: u32) {
        let [last, second, third, _] = self.0;
        if distance != last {
            self.0 = [distance, last, second, third];
        }
    }
}
