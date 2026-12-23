//! The optimal parse of levels 10 and 11.
//!
//! A segment is parsed on its own: its commands depend on its bytes, on the
//! last window of bytes in front of it and, in the first window of the
//! stream, on its position, but not on earlier calls. So several threads
//! can parse segments of one stream at the same time.
//!
//! First every match that may be of use is found ([`matches`], [`index`]).
//! Then a shortest path over the positions of the segment ([`path`]) gives
//! the commands that cost least, at prices that are first guessed from the
//! data and then learned from the commands of the pass before ([`prices`]).

mod index;
mod matches;
mod path;
mod prices;
#[cfg(test)]
mod tests;

use alloc::vec::Vec;
use core::ops::Range;

use super::super::window_size;
use super::command::Command;
use super::level::Level;
use matches::{Finder, Match, Shape};
use path::{Effort, Matches, Path, Ring, Segment, WORD_SHIFT};
use prices::{Counts, Prices};

/// What a level does.
struct Settings {
    shapes: &'static [Shape],
    effort: Effort,
    passes: usize,
}

const fn shape(key: usize, ways: usize, bits: u32) -> Shape {
    Shape { key, ways, bits }
}

static SETTINGS: [Settings; 2] = [
    Settings {
        shapes: &[
            shape(2, 1, 16),
            shape(3, 2, 16),
            shape(4, 4, 17),
            shape(6, 4, 18),
            shape(8, 4, 19),
            shape(16, 4, 19),
        ],
        effort: Effort {
            starts: 1,
            far_starts: 1,
            long: 150,
        },
        passes: 1,
    },
    Settings {
        shapes: &[
            shape(2, 1, 16),
            shape(3, 4, 16),
            shape(4, 8, 17),
            shape(5, 4, 18),
            shape(6, 4, 19),
            shape(8, 4, 20),
            shape(12, 4, 20),
            shape(16, 4, 20),
            shape(32, 4, 20),
        ],
        effort: Effort {
            starts: 5,
            far_starts: 2,
            long: 325,
        },
        passes: 2,
    },
];

/// The last four distances at the start of a stream.
const FIRST_RING: Ring = [4, 11, 15, 16];

/// The parse of a stream or of some segments of it.
pub(super) struct Optimal {
    finder: Finder,
    settings: &'static Settings,
    window: usize,
    matches: Matches,
    path: Path,
    prices: Prices,
}

impl Optimal {
    /// `level` is 10 or 11. `len_hint` is the length of the stream if it is
    /// known: all objects for one stream need the same.
    pub(super) fn new(level: Level, window_bits: u32, len_hint: Option<usize>) -> Self {
        let settings = &SETTINGS[usize::from(level.get() >= 11)];
        let window = window_size(window_bits);
        Self {
            finder: Finder::new(settings.shapes, window, len_hint.unwrap_or(window)),
            settings,
            window,
            matches: Matches::default(),
            path: Path::default(),
            prices: Prices::new(),
        }
    }

    /// Gets ready for another stream.
    pub(super) fn reset(&mut self) {
        self.finder.reset();
    }

    /// Enters the positions in front of `end`, as if the segments there had
    /// been parsed.
    pub(super) fn prime(&mut self, data: &[u8], end: usize) {
        self.finder.prime(data, end);
    }

    /// Moves all positions down after the first `by` bytes of the data are
    /// dropped.
    pub(super) fn rebase(&mut self, by: usize) {
        self.finder.rebase(by);
    }

    /// Appends the commands for the segment `data[range]`, which starts at
    /// `position` in the stream. `data[..range.start]` ends with the bytes
    /// of the stream in front of it, at least a window of them if there are
    /// so many.
    pub(super) fn parse(
        &mut self,
        data: &[u8],
        range: Range<usize>,
        position: u64,
        commands: &mut Vec<Command>,
    ) {
        let segment = Segment {
            data,
            start: range.start,
            end: range.end,
            reach: usize::try_from(position)
                .unwrap_or(usize::MAX)
                .min(self.window),
            window: self.window,
        };
        let ring = if position == 0 { FIRST_RING } else { [0; 4] };
        self.find(&segment);
        let bytes = &data[range];
        let first = commands.len();
        self.prices.guess(bytes);
        for pass in 0..self.settings.passes {
            if pass > 0 {
                self.prices
                    .learn(bytes, &Counts::new(bytes, &commands[first..]));
                commands.truncate(first);
            }
            self.path.run(
                &segment,
                ring,
                &self.matches,
                &self.prices,
                self.settings.effort,
                commands,
            );
        }
    }

    /// Finds the matches of a segment.
    fn find(&mut self, segment: &Segment<'_>) {
        let &Segment {
            data, start, end, ..
        } = segment;
        let long = self.settings.effort.long;
        let list = &mut self.matches.list;
        let ends = &mut self.matches.ends;
        list.clear();
        ends.clear();
        ends.reserve(end - start);
        self.finder.begin(data, start, end);
        let mut skip_to = start;
        for at in start..end {
            if at < skip_to {
                ends.push(list.len() as u32);
                continue;
            }
            let first = list.len();
            let max_distance = segment.max_distance(at - start).min(at);
            self.finder.search(data, at, end, max_distance, long, list);
            let longest = list[first..].last().map_or(1, |m| m.len as usize);
            if longest > long {
                skip_to = at + longest;
                self.finder.skip(data, skip_to, end);
            } else {
                add_words(&data[at..end], max_distance, longest, list);
            }
            ends.push(list.len() as u32);
        }
    }
}

/// Appends the words of the static dictionary that make more than `longest`
/// bytes at the start of `data`.
fn add_words(data: &[u8], max_distance: usize, longest: usize, list: &mut Vec<Match>) {
    let mut words = index::NO_WORDS;
    let most = index::find(data, &mut words);
    for (len, word) in words.iter().enumerate().take(most + 1).skip(longest + 1) {
        if word.len != 0 {
            list.push(Match {
                distance: max_distance as u32 + 1 + word.id,
                len: len as u32 | word.len << WORD_SHIFT,
            });
        }
    }
}
