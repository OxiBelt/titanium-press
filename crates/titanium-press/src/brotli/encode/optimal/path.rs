//! The cheapest commands for a segment at given prices.
//!
//! A shortest path over the positions of the segment, where each command
//! leads from the end of a copy to the end of the next one. The path keeps
//! one way to each position, the cheapest, with its last four distances.

use alloc::vec::Vec;

use super::super::super::codes::{copy_code, insert_code};
use super::super::command::{Command, SHORT_CODES};
use super::matches::{Match, common_prefix};
use super::prices::{Prices, distance_symbol};

/// The last four distances, the latest first. 0 is one that is not known.
pub(super) type Ring = [u32; 4];

/// The distances that the short codes stand for: an entry of the ring and
/// what is added to it.
const SHORT: [(u8, i8); SHORT_CODES as usize] = [
    (0, 0),
    (1, 0),
    (2, 0),
    (3, 0),
    (0, -1),
    (0, 1),
    (0, -2),
    (0, 2),
    (0, -3),
    (0, 3),
    (1, -1),
    (1, 1),
    (1, -2),
    (1, 2),
    (1, -3),
    (1, 3),
];

/// The ring behind a copy with this distance code.
pub(super) fn advance(ring: Ring, code: u32, distance: u32, word: bool) -> Ring {
    if code == 0 || word {
        ring
    } else {
        [distance, ring[0], ring[1], ring[2]]
    }
}

const NEVER: u32 = u32::MAX;

/// The last command on the way to a position.
#[derive(Clone, Copy, Debug, Default)]
struct Step {
    insert: u32,
    /// The bytes that the copy makes.
    output: u32,
    /// The length of the word if it is one, else 0.
    word: u32,
    /// The distance code.
    code: u32,
}

/// A position where a command may start.
#[derive(Clone, Copy, Debug, Default)]
struct Start {
    at: u32,
    /// The price up to here beyond that of literals only, at most 0.
    gain: i32,
    ring: Ring,
}

/// The best starts so far, the best first.
struct Starts {
    starts: [Start; Self::KEPT],
    len: usize,
}

impl Starts {
    const KEPT: usize = 8;

    fn push(&mut self, start: Start) {
        let mut at = self.len.min(Self::KEPT - 1);
        if self.len == Self::KEPT && self.starts[at].gain < start.gain {
            return;
        }
        while at > 0 && self.starts[at - 1].gain >= start.gain {
            self.starts[at] = self.starts[at - 1];
            at -= 1;
        }
        self.starts[at] = start;
        self.len = (self.len + 1).min(Self::KEPT);
    }
}

/// What is searched.
#[derive(Clone, Copy, Debug)]
pub(super) struct Effort {
    /// The starts tried with short distance codes, and with all distances.
    pub(super) starts: usize,
    pub(super) far_starts: usize,
    /// Longer matches are taken as a whole.
    pub(super) long: usize,
}

/// The matches of a segment, found once for several passes.
#[derive(Default)]
pub(super) struct Matches {
    pub(super) list: Vec<Match>,
    /// Where the matches of each position end in the list.
    pub(super) ends: Vec<u32>,
}

/// A match with a length above this has the length of a word on top.
pub(super) const WORD_SHIFT: u32 = 24;

/// A segment and what is in front of it.
#[derive(Clone, Copy)]
pub(super) struct Segment<'a> {
    pub(super) data: &'a [u8],
    /// Where the segment starts and ends in the data.
    pub(super) start: usize,
    pub(super) end: usize,
    /// How far back a distance reaches at the start.
    pub(super) reach: usize,
    pub(super) window: usize,
}

impl Segment<'_> {
    pub(super) fn len(&self) -> usize {
        self.end - self.start
    }

    /// How far back a distance reaches at the position `i` of the segment.
    #[inline(always)]
    pub(super) fn max_distance(&self, i: usize) -> usize {
        (self.reach + i).min(self.window)
    }
}

/// The scratch memory of the search.
#[derive(Default)]
pub(super) struct Path {
    costs: Vec<u32>,
    steps: Vec<Step>,
    rings: Vec<Ring>,
}

impl Path {
    /// Appends the commands for `segment` to `commands`.
    pub(super) fn run(
        &mut self,
        segment: &Segment<'_>,
        ring: Ring,
        matches: &Matches,
        prices: &Prices,
        effort: Effort,
        commands: &mut Vec<Command>,
    ) {
        let n = segment.len();
        self.costs.clear();
        self.costs.resize(n + 1, NEVER);
        self.steps.resize(n + 1, Step::default());
        self.rings.resize(n + 1, Ring::default());
        self.costs[0] = 0;
        self.rings[0] = ring;
        let mut starts = Starts {
            starts: [Start::default(); Starts::KEPT],
            len: 0,
        };
        let mut from = 0;
        let mut skip_to = 0;
        for i in 0..n {
            self.arrive(i, &prices.literals, &mut starts);
            let to = matches.ends[i] as usize;
            let found = &matches.list[from..to];
            from = to;
            if i < skip_to || i + 2 > n {
                continue;
            }
            let longest = self.leave(segment, i, found, prices, effort, &starts);
            if longest > effort.long {
                skip_to = i + longest;
            }
        }
        self.trace(n, prices, commands);
    }

    /// The position `i` becomes a start if the way to it is worth it.
    #[inline(always)]
    fn arrive(&mut self, i: usize, literals: &[u32], starts: &mut Starts) {
        let cost = self.costs[i];
        if cost > literals[i] {
            return;
        }
        if i > 0 {
            let step = self.steps[i];
            let copy = i - step.output as usize;
            let before = self.rings[copy - step.insert as usize];
            let word = step.word != 0;
            self.rings[i] = if step.code < SHORT_CODES {
                let (entry, offset) = SHORT[step.code as usize];
                let distance = before[usize::from(entry)].wrapping_add_signed(i32::from(offset));
                advance(before, step.code, distance, word)
            } else {
                advance(before, step.code, step.code - (SHORT_CODES - 1), word)
            };
        }
        starts.push(Start {
            at: i as u32,
            gain: cost.wrapping_sub(literals[i]).cast_signed(),
            ring: self.rings[i],
        });
    }

    /// Tries the commands whose copy starts at `i`. Returns the most bytes
    /// that a copy makes.
    fn leave(
        &mut self,
        segment: &Segment<'_>,
        i: usize,
        found: &[Match],
        prices: &Prices,
        effort: Effort,
        starts: &Starts,
    ) -> usize {
        let n = segment.len();
        let data = &segment.data[..segment.end];
        let at = segment.start + i;
        let max_distance = segment.max_distance(i) as u32;
        let literals = prices.literals[i];
        let cost_at = |start: &Start| literals.wrapping_add_signed(start.gain);
        let shortest = self.shortest(i, cost_at(&starts.starts[0]) + prices.lowest);
        let mut longest = 0;
        for (k, start) in starts.starts[..starts.len].iter().enumerate() {
            if k >= effort.starts {
                break;
            }
            let insert = i as u32 - start.at;
            let insert_code = insert_code(insert);
            let base = cost_at(start);
            let commands = &prices.commands[insert_code];
            let mut best = shortest - 1;
            for (code, &(entry, offset)) in SHORT.iter().enumerate() {
                if i + best >= n {
                    break;
                }
                let known = start.ring[usize::from(entry)];
                if known == 0 {
                    continue;
                }
                let distance = known.wrapping_add_signed(i32::from(offset));
                if distance.wrapping_sub(1) >= max_distance {
                    continue;
                }
                let copy = at - distance as usize;
                if data[copy + best] != data[at + best] {
                    continue;
                }
                let len = common_prefix(data, copy, at, n - i);
                if len <= best {
                    continue;
                }
                let step = Step {
                    insert,
                    output: 0,
                    word: 0,
                    code: code as u32,
                };
                let distance_price = prices.distances[code];
                for len in best + 1..=len {
                    let copy_code = copy_code(len as u32);
                    let cost = if code == 0 && insert_code < 8 && copy_code < 16 {
                        base + prices.repeats[insert_code][copy_code]
                    } else {
                        base + distance_price + commands[copy_code]
                    };
                    self.relax(i, len, cost, step);
                }
                best = len;
                longest = longest.max(len);
            }
            if k >= effort.far_starts {
                continue;
            }
            let mut len = shortest;
            for found in found {
                let word = found.len >> WORD_SHIFT;
                let most = (found.len & ((1 << WORD_SHIFT) - 1)) as usize;
                let code = found.distance + (SHORT_CODES - 1);
                let base = base + prices.distances[distance_symbol(code).0];
                let step = Step {
                    insert,
                    output: 0,
                    word,
                    code,
                };
                if word != 0 || most > effort.long {
                    len = len.max(most);
                }
                while len <= most {
                    let copy_code = copy_code(if word != 0 { word } else { len as u32 });
                    self.relax(i, len, base + commands[copy_code], step);
                    len += 1;
                }
                if word == 0 {
                    longest = longest.max(most);
                }
            }
        }
        longest
    }

    #[inline(always)]
    fn relax(&mut self, i: usize, len: usize, cost: u32, step: Step) {
        let to = i + len;
        if cost < self.costs[to] {
            self.costs[to] = cost;
            self.steps[to] = Step {
                output: len as u32,
                ..step
            };
        }
    }

    /// The shortest copy from `i` that can lead anywhere for less than the
    /// known ways, if a command costs at least `lowest`.
    #[inline(always)]
    fn shortest(&self, i: usize, mut lowest: u32) -> usize {
        let mut len = 2;
        // Longer copies have more extra bits.
        let mut bucket = 4;
        let mut next = 10;
        while let Some(&cost) = self.costs.get(i + len) {
            if cost > lowest {
                break;
            }
            len += 1;
            if len == next {
                lowest += super::prices::BIT;
                next += bucket;
                bucket *= 2;
            }
        }
        len
    }

    /// Appends the commands of the best way to the end.
    fn trace(&mut self, n: usize, prices: &Prices, commands: &mut Vec<Command>) {
        // The rest behind the last copy consists of literals.
        let all = prices.literals[n];
        let mut last = 0;
        let mut lowest = all + prices.lowest;
        for i in 1..=n {
            if self.costs[i] == NEVER {
                continue;
            }
            let rest = if i == n { 0 } else { prices.lowest };
            let cost = self.costs[i] + (all - prices.literals[i]) + rest;
            if cost <= lowest {
                lowest = cost;
                last = i;
            }
        }
        let first = commands.len();
        if last < n {
            commands.push(Command {
                insert: (n - last) as u32,
                ..Command::default()
            });
        }
        while last > 0 {
            let step = self.steps[last];
            commands.push(Command {
                insert: step.insert,
                copy: if step.word != 0 {
                    step.word
                } else {
                    step.output
                },
                output: step.output,
                distance: step.code,
            });
            last -= (step.insert + step.output) as usize;
        }
        commands[first..].reverse();
    }
}
