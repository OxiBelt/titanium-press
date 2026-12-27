//! What the parse of a segment knows about distances.

use super::command::{Command, SHORT_CODES};
use crate::dictionary::PreparedDictionary;

/// Where a segment is in its stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Place {
    /// Its offset in the stream.
    pub(super) position: u64,
    /// The bytes in front of it that copies may come from: back to the start
    /// of its stripe, and at most a window.
    pub(super) history: usize,
}

impl Place {
    /// The place of a segment at `position` in a stream with stripes of
    /// `stripe` bytes and a window of `window` bytes.
    pub(super) fn new(position: u64, stripe: u64, window: usize) -> Self {
        Self {
            position,
            history: (position % stripe).min(window as u64) as usize,
        }
    }
}

/// A copy that a command may have.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Copy {
    /// The number of bytes that it makes. 0 if there is no copy.
    pub(super) len: u32,
    /// The length of the word if it is one of the static dictionary, else 0.
    pub(super) word: u32,
    pub(super) distance: u32,
    /// What it is worth.
    pub(super) score: i32,
}

/// The longest available copy from the raw dictionary. Compare no more
/// than the suffix itself, even if the input continues in the window.
/// Unlike static words, these references enter the recent distances.
pub(super) fn prefix_copy(
    dictionary: &PreparedDictionary,
    next: &[u8],
    reach: u32,
) -> Option<Copy> {
    let bytes = dictionary.bytes();
    let mut best = None;
    let mut longest = 3;
    for start in dictionary.candidates(next) {
        let suffix = &bytes[start..];
        let len = suffix.iter().zip(next).take_while(|(a, b)| a == b).count();
        if len > longest {
            // Invert dictionary_address in RFC 9841 section 3. Reach is
            // the full window available to a decoder, even at a stripe.
            best = Some(Copy {
                len: len as u32,
                distance: reach + suffix.len() as u32,
                ..Copy::default()
            });
            if len == next.len() {
                break;
            }
            longest = len;
        }
    }
    best
}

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

    /// The last distance, or 0.
    pub(super) fn last(self) -> u32 {
        self.0[0]
    }

    /// The distances of the first `N` short codes. One that a code cannot
    /// have is 0 or beyond any window.
    #[inline(always)]
    pub(super) fn distances<const N: usize>(self) -> [u32; N] {
        core::array::from_fn(|code| self.distance(code))
    }

    #[inline(always)]
    fn distance(self, code: usize) -> u32 {
        // What the codes from 4 on add to the last distance, and those from
        // 10 on to the one before it.
        const ADD: [i32; 6] = [-1, 1, -2, 2, -3, 3];
        let (known, add) = match code {
            0..4 => (self.0[code % 4], 0),
            4..10 => (self.0[0], ADD[(code - 4) % 6]),
            _ => (self.0[1], ADD[(code - 10) % 6]),
        };
        if known == 0 {
            0
        } else {
            known.wrapping_add_signed(add)
        }
    }

    /// The code of a distance: a short one if there is one.
    #[inline(always)]
    fn code(self, distance: u32) -> u32 {
        // The codes for a difference of -3 to 3, in a digit each.
        const LAST: u32 = 0x975_0468;
        const SECOND: u32 = 0xfdb_1ace;
        let [last, second, third, fourth] = self.0;
        // 3 stands for no difference.
        let near = |known: u32| {
            let difference = distance.wrapping_add(3).wrapping_sub(known);
            if known == 0 { u32::MAX } else { difference }
        };
        if distance == last {
            0
        } else if distance == second {
            1
        } else if near(last) < 7 {
            LAST >> (4 * near(last)) & 15
        } else if near(second) < 7 {
            SECOND >> (4 * near(second)) & 15
        } else if distance == third {
            2
        } else if distance == fourth {
            3
        } else {
            distance + SHORT_CODES - 1
        }
    }

    /// The command of `insert` literals and `copy`. Notes its distance.
    #[inline(always)]
    pub(super) fn command(&mut self, insert: u32, copy: Copy) -> Command {
        let Copy {
            len,
            word,
            distance,
            ..
        } = copy;
        if word != 0 {
            // Words do not count as distances.
            return Command {
                insert,
                copy: word,
                output: len,
                distance: distance + SHORT_CODES - 1,
            };
        }
        let code = self.code(distance);
        if code != 0 {
            let [last, second, third, _] = self.0;
            self.0 = [distance, last, second, third];
        }
        Command {
            insert,
            copy: len,
            output: len,
            distance: code,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_copies_stop_at_the_end_and_update_recent_distances() {
        let prefix = PreparedDictionary::new(b"abc12345").unwrap();
        let mut recent = Recent::new(0);
        let found = prefix_copy(&prefix, b"12345abc", 39).unwrap();
        assert_eq!((found.len, found.distance), (5, 44));
        assert_eq!(recent.command(0, found).distance, 44 + SHORT_CODES - 1);
        assert_eq!(recent.command(0, found).distance, 0);
        assert_eq!(recent.distances(), [44, 4, 11, 15]);
    }

    #[test]
    fn a_known_distance_has_its_short_code() {
        let recent = Recent([100, 50, 7, 1000]);
        let distances = [
            100, 50, 7, 1000, 99, 101, 98, 102, 97, 103, 49, 51, 48, 52, 47, 53,
        ];
        assert_eq!(recent.distances(), distances);
        for (code, distance) in distances.into_iter().enumerate() {
            assert_eq!(recent.code(distance), code as u32);
        }
        for distance in [1, 4, 46, 54, 96, 104, 999, 1001] {
            assert_eq!(recent.code(distance), distance + 15);
        }
    }

    #[test]
    fn the_smallest_code_wins() {
        assert_eq!(Recent([10, 10, 10, 10]).code(10), 0);
        assert_eq!(Recent([10, 11, 12, 11]).code(11), 1);
        // The last distance and 2 more rather than the third one.
        assert_eq!(Recent([10, 11, 12, 13]).code(12), 7);
        assert_eq!(Recent([10, 40, 42, 13]).code(42), 13);
    }

    #[test]
    fn nothing_is_known_behind_the_first_segment() {
        assert_eq!(Recent::new(0).distances(), [4, 11, 15, 16]);
        let mut recent = Recent::new(1 << 20);
        assert_eq!(recent.distances(), [0; 16]);
        // Small distances are not close to an unknown one.
        for distance in 1..10 {
            assert_eq!(recent.code(distance), distance + 15);
        }
        // Neither do distances of 0 or less get a code.
        let copy = Copy {
            len: 5,
            distance: 2,
            ..Copy::default()
        };
        assert_eq!(recent.command(3, copy).distance, 17);
        let distances: [u32; 16] = recent.distances();
        assert_eq!(distances[..8], [2, 0, 0, 0, 1, 3, 0, 4]);
        assert!(distances[8] > 1 << 30);
        assert_eq!(distances[9..], [5, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn only_new_distances_of_the_window_are_noted() {
        let mut recent = Recent::new(0);
        let mut command = |distance, word| {
            let copy = Copy {
                len: 6,
                word,
                distance,
                score: 0,
            };
            recent.command(2, copy)
        };
        assert_eq!(command(4, 0).distance, 0);
        let word = command(4, 7);
        assert_eq!((word.copy, word.output, word.distance), (7, 6, 19));
        assert_eq!(command(15, 0).distance, 2);
        assert_eq!(command(4, 0).distance, 1);
        assert_eq!(command(100, 0).distance, 115);
        assert_eq!(recent, Recent([100, 4, 15, 4]));
    }
}
