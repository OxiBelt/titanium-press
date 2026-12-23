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
//! bytes and then learned from the commands of the pass before
//! ([`prices`]).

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
use index::MAX_WORDS;
use matches::{Finder, Match, Shape};
use path::{Effort, Path, Ring};
use prices::Prices;

/// What a level does.
#[derive(Clone, Copy, Debug)]
struct Settings {
    /// The tables of the match finder, by increasing key length.
    shapes: &'static [Shape],
    /// A longer match is taken as a whole, and none is searched inside it.
    long: usize,
    /// The search passes one after the other. The first ones only serve to
    /// learn the prices.
    passes: &'static [Effort],
}

const fn shape(key: usize, bits: u32) -> Shape {
    Shape { key, bits }
}

const LEVEL_10: Settings = Settings {
    shapes: &[
        shape(3, 16),
        shape(4, 17),
        shape(6, 19),
        shape(8, 20),
        shape(12, 20),
        shape(16, 20),
        shape(32, 19),
        shape(64, 18),
    ],
    long: 150,
    passes: &[Effort { rings: 1, slack: 0 }, Effort { rings: 2, slack: 4 }],
};

const LEVEL_11: Settings = Settings {
    shapes: &[
        shape(2, 16),
        shape(3, 16),
        shape(4, 18),
        shape(5, 20),
        shape(6, 20),
        shape(8, 21),
        shape(12, 20),
        shape(16, 20),
        shape(24, 19),
        shape(32, 19),
        shape(48, 18),
        shape(64, 18),
        shape(128, 18),
    ],
    long: 325,
    passes: &[
        Effort { rings: 8, slack: 0 },
        Effort { rings: 8, slack: 2 },
        Effort { rings: 8, slack: 7 },
    ],
};

/// The last four distances at the start of a stream.
const FIRST_RING: Ring = [4, 11, 15, 16];

/// A segment and what is in front of it.
#[derive(Clone, Copy)]
struct Segment<'a> {
    data: &'a [u8],
    /// Where the segment starts and ends in the data.
    start: usize,
    end: usize,
    /// How far back a distance reaches at the start.
    reach: usize,
    window: usize,
}

impl Segment<'_> {
    fn bytes(&self) -> &[u8] {
        &self.data[self.start..self.end]
    }

    const fn len(&self) -> usize {
        self.end - self.start
    }

    /// How far back a distance reaches at the position `i` of the segment.
    #[inline(always)]
    fn max_distance(&self, i: usize) -> usize {
        (self.reach + i).min(self.window)
    }

    /// The two bytes in front of the position `i`, the last one first, and
    /// 0 for those in front of the stream.
    fn before(&self, i: usize) -> [u8; 2] {
        [1, 2].map(|back| {
            if self.reach + i >= back {
                self.data[self.start + i - back]
            } else {
                0
            }
        })
    }
}

/// The matches of a segment. They are found once for all passes.
#[derive(Default)]
struct Matches {
    list: Vec<Match>,
    /// Where those of each position start in the list, and the end.
    starts: Vec<u32>,
}

impl Matches {
    /// The matches at the position `i`.
    #[inline(always)]
    fn at(&self, i: usize) -> &[Match] {
        &self.list[self.starts[i] as usize..self.starts[i + 1] as usize]
    }
}

/// The parse of a stream or of some segments of it.
pub(super) struct Optimal {
    finder: Finder,
    settings: Settings,
    window: usize,
    matches: Matches,
    path: Path,
    prices: Prices,
}

impl Optimal {
    /// `level` is 10 or 11. `len_hint` is the length of the stream if it is
    /// known: a short one needs less memory. All objects for the segments of
    /// one stream need the same.
    pub(super) fn new(level: Level, window_bits: u32, len_hint: Option<usize>) -> Self {
        let settings = if level.get() <= 10 {
            LEVEL_10
        } else {
            LEVEL_11
        };
        let window = window_size(window_bits);
        Self {
            finder: Finder::new(settings.shapes, window, len_hint.unwrap_or(window)),
            settings,
            window,
            matches: Matches::default(),
            path: Path::default(),
            prices: Prices::default(),
        }
    }

    /// Gets ready for another stream.
    pub(super) fn reset(&mut self) {
        self.finder.reset();
    }

    /// Enters the positions in front of `end` that are not entered, at most
    /// a window of them. Afterwards the segment that starts there can be
    /// parsed as if those before it had been parsed.
    pub(super) fn prime(&mut self, data: &[u8], end: usize) {
        self.finder.prime(data, end);
    }

    /// Moves all positions down after the caller dropped the first `by`
    /// bytes of its data.
    pub(super) fn rebase(&mut self, by: usize) {
        self.finder.rebase(by);
    }

    /// Appends the commands for the segment `data[range]`, of at most 1 MiB,
    /// which starts at `position` in the stream. The data in front of it ends
    /// with the last window of bytes before `position`, or with all of them.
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
                .min(self.window)
                .min(range.start),
            window: self.window,
        };
        self.find(&segment);
        let ring = if position == 0 { FIRST_RING } else { [0; 4] };
        let first = commands.len();
        self.prices.guess(&segment);
        for (pass, &effort) in self.settings.passes.iter().enumerate() {
            if pass > 0 {
                self.prices.learn(&segment, &commands[first..]);
                commands.truncate(first);
            }
            let matches = (&self.matches, self.settings.long);
            self.path
                .run(&segment, ring, matches, &self.prices, effort, commands);
        }
    }

    /// Finds the matches of a segment.
    fn find(&mut self, segment: &Segment<'_>) {
        let data = &segment.data[..segment.end];
        let long = self.settings.long;
        let Matches { list, starts } = &mut self.matches;
        list.clear();
        starts.clear();
        starts.reserve(segment.len() + 1);
        self.finder.begin(data, segment.start);
        let mut skip_to = 0;
        for i in 0..segment.len() {
            starts.push(list.len() as u32);
            if i < skip_to {
                continue;
            }
            let at = segment.start + i;
            let max_distance = segment.max_distance(i);
            let longest = self.finder.search(data, at, max_distance, long, list);
            if longest > long {
                skip_to = i + longest;
            } else {
                add_words(&data[at..], max_distance, longest, list);
            }
        }
        starts.push(list.len() as u32);
    }
}

/// Appends the words of the static dictionary that make more than `longest`
/// bytes at the start of `data`.
fn add_words(data: &[u8], max_distance: usize, longest: usize, list: &mut Vec<Match>) {
    if longest >= MAX_WORDS {
        return;
    }
    let mut words = index::NO_WORDS;
    let most = index::find(data, &mut words);
    for (len, word) in words.iter().enumerate().take(most + 1).skip(longest + 1) {
        if word.len != 0 {
            let distance = max_distance as u32 + 1 + word.id;
            list.push(Match::of_word(distance, len, word.len));
        }
    }
}
