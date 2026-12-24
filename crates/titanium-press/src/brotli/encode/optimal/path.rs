//! The cheapest commands for a segment at given prices.
//!
//! A shortest path over the positions of the segment, where each command
//! leads from the end of a copy to the end of the next one. The path keeps
//! one way to each position, the cheapest, with its last four distances. So
//! it can miss a way that costs more at first and then has the better last
//! distances.

use alloc::vec::Vec;

use super::super::super::codes::{COPY, copy_code, insert_code};
use super::super::super::context::DISTANCE_CONTEXTS;
use super::super::command::{Command, SHORT_CODES};
use super::matches::{Match, common_prefix, load};
use super::prices::{BIT, Prices, Table, distance_symbol};
use super::{Matches, Segment};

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
/// The codes of a distance plus `3 - i`, for `i` from 0 to 6, if it is the
/// last distance or the one before it.
const AROUND: [[u8; 7]; 2] = [[9, 7, 5, 0, 4, 6, 8], [15, 13, 11, 1, 10, 12, 14]];

/// The distance of a short code.
fn short_distance(ring: Ring, code: usize) -> u32 {
    let (entry, offset) = SHORT[code];
    ring[usize::from(entry)].wrapping_add_signed(i32::from(offset))
}

/// The cost of a position that no way leads to.
const NEVER: u32 = u32::MAX;

/// The last command on the way to a position.
#[derive(Clone, Copy, Debug, Default)]
struct Step {
    insert: u32,
    /// The bytes that the copy makes.
    output: u32,
    /// The length of the word of the static dictionary if it is one.
    word: u32,
    /// The distance code.
    code: u32,
}

/// A position where a command may start.
#[derive(Clone, Copy, Debug, Default)]
struct Start {
    at: u32,
    /// The cost up to here beyond that of literals only, at most 0.
    gain: i32,
    ring: Ring,
}

/// The best starts so far, the best first.
#[derive(Default)]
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

    /// The starts of which none is worse than the best by more than
    /// `slack`.
    fn within(&self, slack: i32) -> &[Start] {
        let starts = &self.starts[..self.len];
        let bound = starts.first().map_or(0, |start| start.gain) + slack;
        let count = starts.iter().take_while(|start| start.gain <= bound);
        &starts[..count.count()]
    }
}

/// How hard a pass tries.
#[derive(Clone, Copy, Debug)]
pub(super) struct Effort {
    /// The most starts whose last distances are tried.
    pub(super) rings: usize,
    /// How much worse than the best a start may be, in bits.
    pub(super) slack: u32,
}

/// A position of the segment where a copy may start.
struct Here<'a> {
    segment: &'a Segment<'a>,
    /// The position in the segment.
    i: usize,
    table: &'a Table,
    /// The price of all literals in front.
    literals: u32,
    /// The starts of the commands, at least one.
    starts: &'a [Start],
    /// The shortest copy that can be of use.
    shortest: usize,
}

/// Copies of several lengths with one distance code.
#[derive(Clone, Copy, Debug, Default)]
struct Copy {
    code: u32,
    from: usize,
    to: usize,
}

/// The cheapest literals in front of a copy, by copy code in blocks of
/// eight.
struct Row {
    /// The cost up to the end of the copy without its distance.
    costs: [[u32; 8]; 3],
    /// The number of literals.
    inserts: [[u32; 8]; 3],
    /// The blocks in use.
    blocks: usize,
}

impl Row {
    /// For copy lengths of up to `most`.
    #[inline(always)]
    fn new(most: usize) -> Self {
        Self {
            costs: [[NEVER / 2; 8]; 3],
            inserts: [[0; 8]; 3],
            blocks: copy_code(most as u32) / 8 + 1,
        }
    }

    /// Takes `insert` literals where they are cheaper.
    #[inline(always)]
    fn join(&mut self, base: u32, insert: u32, prices: &[[u32; 8]; 3]) {
        let rows = self.costs.iter_mut().zip(&mut self.inserts).zip(prices);
        for ((costs, inserts), prices) in rows.take(self.blocks) {
            // Selects rather than branches, for vector instructions.
            for i in 0..8 {
                let cost = base + prices[i];
                let less = cost < costs[i];
                costs[i] = if less { cost } else { costs[i] };
                inserts[i] = if less { insert } else { inserts[i] };
            }
        }
    }

    /// The cost and the literals for a copy code.
    #[inline(always)]
    fn get(&self, code: usize) -> (u32, u32) {
        (
            self.costs[code / 8][code % 8],
            self.inserts[code / 8][code % 8],
        )
    }
}

/// The price of a distance symbol behind a copy with this copy code. The
/// context depends on the first copy codes, which have one length each.
#[inline(always)]
fn distance_price(table: &Table, copy_code: usize, symbol: usize) -> u32 {
    table.distances[copy_code.min(DISTANCE_CONTEXTS - 1)][symbol]
}

/// The scratch memory of the search.
#[derive(Default)]
pub(super) struct Path {
    costs: Vec<u32>,
    steps: Vec<Step>,
    /// The last distances behind each position that is a start.
    rings: Vec<Ring>,
}

impl Path {
    /// Appends the commands for `segment` to `commands`. A match longer than
    /// `long` is taken as a whole.
    pub(super) fn run(
        &mut self,
        segment: &Segment<'_>,
        ring: Ring,
        (matches, long): (&Matches, usize),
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
        let mut starts = Starts::default();
        let mut skip_to = 0;
        for i in 0..n {
            self.arrive(i, &prices.literals, &mut starts);
            if i < skip_to {
                continue;
            }
            let literals = prices.literals[i];
            let table = prices.table(i);
            let starts = starts.within((effort.slack * BIT) as i32);
            let best = literals.wrapping_add_signed(starts[0].gain);
            let here = Here {
                segment,
                i,
                table,
                literals,
                starts,
                shortest: self.shortest(i, best + table.lowest),
            };
            let near = self.short_codes(&here, effort.rings);
            let far = self.other_codes(&here, matches.at(i), long);
            let longest = near.max(far);
            if longest > long {
                skip_to = i + longest;
            }
        }
        self.trace(prices, commands);
    }

    /// The position `i` becomes a start if a way to it costs less than its
    /// literals.
    #[inline(always)]
    fn arrive(&mut self, i: usize, literals: &[u32], starts: &mut Starts) {
        let cost = self.costs[i];
        if cost > literals[i] {
            return;
        }
        if i > 0 {
            let step = self.steps[i];
            let ring = self.rings[i - (step.output + step.insert) as usize];
            // The last distance and words do not enter the ring.
            self.rings[i] = if step.code == 0 || step.word != 0 {
                ring
            } else if step.code < SHORT_CODES {
                let distance = short_distance(ring, step.code as usize);
                [distance, ring[0], ring[1], ring[2]]
            } else {
                [step.code - (SHORT_CODES - 1), ring[0], ring[1], ring[2]]
            };
        }
        starts.push(Start {
            at: i as u32,
            gain: cost.wrapping_sub(literals[i]).cast_signed(),
            ring: self.rings[i],
        });
    }

    /// Tries the copies with short distance codes. Returns the most bytes
    /// that one makes.
    #[inline(always)]
    fn short_codes(&mut self, here: &Here<'_>, rings: usize) -> usize {
        let starts = &here.starts[..here.starts.len().min(rings)];
        let table = here.table;
        let mut longest = 0;
        let mut copies = [Copy::default(); SHORT.len()];
        // Starts with the same ring can make the same copies.
        let mut done = 0_u32;
        for (k, start) in starts.iter().enumerate() {
            if done >> k & 1 != 0 {
                continue;
            }
            let copies = short_copies(here, start.ring, &mut copies);
            let Some(last) = copies.last() else {
                continue;
            };
            longest = longest.max(last.to);
            let mut row = Row::new(last.to);
            let mut repeats = Row::new(last.to);
            for (j, start) in starts.iter().enumerate().skip(k) {
                if start.ring != starts[k].ring {
                    continue;
                }
                done |= 1 << j;
                let insert = here.i as u32 - start.at;
                let code = insert_code(insert);
                let base = here.literals.wrapping_add_signed(start.gain);
                row.join(base, insert, &table.commands[code]);
                if copies[0].code == 0
                    && let Some(prices) = table.repeats.get(code)
                {
                    repeats.join(base, insert, prices);
                }
            }
            for copy in copies {
                self.relax(here.i, *copy, |copy_code| {
                    let (cost, insert) = row.get(copy_code);
                    let cost = cost + distance_price(table, copy_code, copy.code as usize);
                    let repeat = repeats.get(copy_code);
                    if copy.code == 0 && repeat.0 <= cost {
                        repeat
                    } else {
                        (cost, insert)
                    }
                });
            }
        }
        longest
    }

    /// Tries the matches, which come by increasing length and distance.
    /// Returns the most bytes that a copy makes.
    #[inline(always)]
    fn other_codes(&mut self, here: &Here<'_>, matches: &[Match], long: usize) -> usize {
        // The copy code of a word is that of its own length.
        let most = matches
            .iter()
            .map(|found| found.output().max(found.word() as usize))
            .max();
        let Some(most) = most else {
            return 0;
        };
        let table = here.table;
        let mut row = Row::new(most);
        let mut codes = 0_u32;
        for start in here.starts {
            let insert = here.i as u32 - start.at;
            let code = insert_code(insert);
            // An earlier start with the same code is as good or better.
            if codes >> code & 1 == 0 {
                codes |= 1 << code;
                let base = here.literals.wrapping_add_signed(start.gain);
                row.join(base, insert, &table.commands[code]);
            }
        }
        let mut longest = 0;
        let mut from = here.shortest;
        for found in matches {
            let to = found.output();
            let code = found.distance + (SHORT_CODES - 1);
            let symbol = distance_symbol(code);
            let price = |copy_code: usize| {
                let (cost, insert) = row.get(copy_code);
                (cost + distance_price(table, copy_code, symbol), insert)
            };
            if from > to {
                continue;
            }
            if found.word() == 0 {
                if to > long {
                    from = to;
                }
                self.relax(here.i, Copy { code, from, to }, price);
                longest = to;
            } else {
                let (cost, insert) = price(copy_code(found.word()));
                if cost < self.costs[here.i + to] {
                    self.costs[here.i + to] = cost;
                    self.steps[here.i + to] = Step {
                        insert,
                        output: to as u32,
                        word: found.word(),
                        code,
                    };
                }
            }
            from = to + 1;
        }
        longest
    }

    /// Takes a copy of each length from `i` on where it is cheaper than the
    /// known way. `price` gives the cost for a copy code and the number of
    /// literals in front.
    #[inline(always)]
    fn relax(&mut self, i: usize, copy: Copy, price: impl Fn(usize) -> (u32, u32)) {
        let mut from = copy.from;
        let mut copy_code = copy_code(from as u32);
        while from <= copy.to {
            // All lengths with the same copy code cost the same.
            let next = COPY.get(copy_code + 1).map_or(u32::MAX, |code| code.base);
            let to = (next as usize).min(copy.to + 1);
            let (cost, insert) = price(copy_code);
            let costs = &mut self.costs[i + from..i + to];
            let steps = &mut self.steps[i + from..i + to];
            for (output, (known, step)) in (from as u32..).zip(costs.iter_mut().zip(steps)) {
                if cost < *known {
                    *known = cost;
                    *step = Step {
                        insert,
                        output,
                        word: 0,
                        code: copy.code,
                    };
                }
            }
            from = to;
            copy_code += 1;
        }
    }

    /// The shortest copy from `i` that can lead anywhere for less than the
    /// known ways, if its command costs at least `lowest` in all.
    #[inline(always)]
    fn shortest(&self, i: usize, mut lowest: u32) -> usize {
        let costs = &self.costs[i..];
        let mut from = 2;
        // Longer copies have more extra bits.
        let mut range = 4;
        let mut to = 10;
        while from < costs.len() {
            let known = &costs[from..to.min(costs.len())];
            if let Some(at) = known.iter().position(|&cost| cost > lowest) {
                return from + at;
            }
            from = to;
            to += range;
            range *= 2;
            lowest += BIT;
        }
        costs.len()
    }

    /// Appends the commands of the best way to the end.
    fn trace(&self, prices: &Prices, commands: &mut Vec<Command>) {
        // Literals follow the last copy, unless it goes up to the end.
        let n = self.costs.len() - 1;
        let lowest = prices.table(n).lowest;
        let rest = |i: usize| prices.literals[n] - prices.literals[i] + lowest;
        let last = (0..n)
            .rev()
            .filter(|&i| self.costs[i] != NEVER)
            .min_by_key(|&i| self.costs[i] + rest(i))
            .filter(|&i| self.costs[i] + rest(i) < self.costs[n]);
        let mut at = last.unwrap_or(n);
        let first = commands.len();
        if at < n {
            commands.push(Command {
                insert: (n - at) as u32,
                ..Command::default()
            });
        }
        while at > 0 {
            let step = self.steps[at];
            commands.push(Command {
                insert: step.insert,
                copy: if step.word == 0 {
                    step.output
                } else {
                    step.word
                },
                output: step.output,
                distance: step.code,
            });
            at -= (step.insert + step.output) as usize;
        }
        commands[first..].reverse();
    }
}

const ONES: u64 = 0x0101_0101_0101_0101;
const HIGH_BITS: u64 = ONES << 7;

/// The short codes, as bits, that may give copies of more than `best`
/// bytes: those where the first byte and the one at `best` agree. Their
/// distances are not checked. `best` is not behind the end of the data.
#[inline(always)]
fn candidates(data: &[u8], at: usize, best: usize, ring: Ring, max_distance: u32) -> u32 {
    let (first, last) = (data[at], data[at + best]);
    let mut codes = 0;
    for (known, around) in ring.into_iter().zip(&AROUND) {
        if known == 0 {
            continue;
        }
        if known <= 3 || known + 3 > max_distance {
            codes |= around.iter().fold(0, |codes, code| codes | 1 << code);
            continue;
        }
        // Compares the bytes at all seven distances at once.
        let from = at - known as usize - 3;
        let differ = (load(data, from) ^ (u64::from(first) * ONES))
            | (load(data, from + best) ^ (u64::from(last) * ONES));
        let mut same = !(((differ & !HIGH_BITS) + !HIGH_BITS) | differ) & HIGH_BITS;
        same &= u64::MAX >> 8;
        while same != 0 {
            codes |= 1 << around[same.trailing_zeros() as usize / 8];
            same &= same - 1;
        }
    }
    for (code, &known) in ring.iter().enumerate().skip(AROUND.len()) {
        if known.wrapping_sub(1) < max_distance {
            let from = at - known as usize;
            if data[from] == first && data[from + best] == last {
                codes |= 1 << code;
            }
        }
    }
    codes
}

/// Puts the copies that short codes make into `copies` and returns them.
/// Each goes on where the one before it ends.
#[inline(always)]
fn short_copies<'a>(
    here: &Here<'_>,
    ring: Ring,
    copies: &'a mut [Copy; SHORT.len()],
) -> &'a [Copy] {
    let segment = here.segment;
    let data = &segment.data[..segment.end];
    let at = segment.start + here.i;
    let room = segment.end - at;
    let mut best = here.shortest - 1;
    if best >= room {
        return &[];
    }
    let max_distance = segment.max_distance(here.i) as u32;
    let mut codes = candidates(data, at, best, ring, max_distance);
    let mut count = 0;
    while codes != 0 {
        let code = codes.trailing_zeros();
        codes &= codes - 1;
        let distance = short_distance(ring, code as usize);
        if distance.wrapping_sub(1) >= max_distance {
            continue;
        }
        let to = common_prefix(data, at - distance as usize, at, room);
        if to > best {
            let from = best + 1;
            copies[count] = Copy { code, from, to };
            count += 1;
            best = to;
        }
    }
    &copies[..count]
}
