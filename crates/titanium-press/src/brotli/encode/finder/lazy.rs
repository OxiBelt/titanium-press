//! Lazy parsing: a copy waits while the next position has a better one.
//!
//! What a copy is worth is counted in thirtieths of a bit, roughly: a byte
//! that it makes saves the price of a literal, and a distance costs its
//! bits.

use alloc::vec::Vec;
use core::ops::Range;

use super::Input;
use super::bytes::{common, u64_at};
use super::rows::{READ, Rows, View};
use crate::brotli::encode::command::Command;
use crate::brotli::encode::level::Settings;
use crate::brotli::encode::parse::{Copy, Recent};
use crate::brotli::encode::words::{self, Word};

/// The shortest copy found with the rows is about this long.
const KEY: usize = 5;

#[derive(Clone, Debug)]
pub(super) struct Lazy<const N: usize> {
    rows: Rows<N, KEY>,
}

impl<const N: usize> Lazy<N> {
    pub(super) fn new(settings: &Settings, len_hint: Option<usize>) -> Self {
        let rows = Rows::new(Self::row_bits(settings, len_hint));
        Self { rows }
    }

    /// Prepares for a stream of another length. Returns whether the tables
    /// are empty; if not, all that they have has to be in front of it.
    pub(super) fn reset(&mut self, settings: &Settings, len_hint: Option<usize>) -> bool {
        self.rows.resize(Self::row_bits(settings, len_hint))
    }

    /// As many rows as the level has, or fewer if the stream is so short
    /// that it does not fill them.
    fn row_bits(settings: &Settings, len_hint: Option<usize>) -> u32 {
        let rows = len_hint.unwrap_or(usize::MAX) / (N / 2);
        settings.row_bits.min(rows.max(16).ilog2())
    }

    pub(super) fn sweep(&mut self, position: u32, window: u32) {
        self.rows.sweep(position, window);
    }

    /// Appends the commands of a segment, whose copies try the first `R`
    /// short distance codes. The positions in front of `entered` are in the
    /// rows. Returns the first one that is not at the end.
    pub(super) fn parse<const R: usize>(
        &mut self,
        settings: &Settings,
        input: Input<'_>,
        entered: u32,
        commands: &mut Vec<Command>,
    ) -> u32 {
        let settings = *settings;
        let Input { data, base, .. } = input;
        let end = data.len() as u32;
        // Behind this a hash has too few bytes.
        let stop = (end + 1).saturating_sub(READ);
        let rows = &mut self.rows.view();
        enter(rows, data, entered..input.start.min(stop), base);
        let mut recent = Recent::new(input.offset + u64::from(input.start));
        let mut short: [u32; R] = recent.distances();
        let mut words = Words::new(&settings, input);
        let mut at = input.start;
        // The literals since the last copy start here.
        let mut literals = at;
        // Behind this many literals the search gets sparse.
        let mut calm = at + settings.calm;
        // The best copy at the position before, if there is one, and how
        // often such a copy had to give way since the last command.
        let mut held = Copy::default();
        let mut waited = 0;
        while at < stop {
            let here = u64_at(data, at);
            let place = rows.place(here, base.wrapping_add(at));
            let reach = at.min(input.window);
            let mut best = Best::new(&settings, held);
            let mut wanted = best.wanted(1);
            for (code, &distance) in short.iter().enumerate() {
                // 0 wraps to a distance that is too far.
                if distance.wrapping_sub(1) >= reach {
                    continue;
                }
                let from = at - distance;
                let differ = u64_at(data, from) ^ here;
                if differ & wanted != 0 {
                    continue;
                }
                let len = length(data, from, at, differ);
                // Two bytes pay only with the shortest codes.
                if len == 2 && code > 1 {
                    continue;
                }
                let score = settings.byte * len as i32 + settings.short[code];
                if best.take(len, distance, score) {
                    wanted = best.wanted(1);
                }
            }
            if best.copy.len < settings.nice {
                let mut wanted = best.wanted(3);
                for distance in rows.distances(place) {
                    if distance > reach {
                        break;
                    }
                    let from = at - distance;
                    let differ = u64_at(data, from) ^ here;
                    if differ & wanted != 0 {
                        continue;
                    }
                    let len = length(data, from, at, differ);
                    if best.take(len, distance, settings.score(len, distance)) {
                        if len >= settings.nice {
                            break;
                        }
                        wanted = best.wanted(3);
                    }
                }
            }
            if best.copy.len == 0 && at < words.end {
                words.search(&settings, &data[at as usize..], here, reach, &mut best.copy);
            }
            let best = best.copy;
            rows.enter(place);
            at += 1;
            if best.len != 0 {
                held = best;
                waited += 1;
                if waited <= settings.lazy && held.len < settings.nice && at < stop {
                    continue;
                }
                at += 1;
            } else if held.len == 0 {
                if at > calm {
                    let skip = if at > calm + 4 * settings.calm { 8 } else { 4 };
                    let next = (at + skip).min(stop);
                    enter(rows, data, at..next, base);
                    at = next;
                }
                continue;
            }
            // The held copy starts two positions back.
            let start = at - 2;
            commands.push(recent.command(start - literals, held));
            short = recent.distances();
            let next = start + held.len;
            let entered = if best.len != 0 { at - 1 } else { at };
            enter(rows, data, entered..next.min(stop), base);
            at = next;
            literals = at;
            calm = at + held.len + settings.calm;
            held = Copy::default();
            waited = 0;
        }
        if literals < end {
            commands.push(Command {
                insert: end - literals,
                ..Command::default()
            });
        }
        stop.max(entered)
    }
}

/// The best copy at a position so far.
struct Best {
    copy: Copy,
    /// No copy of this many bytes is good enough.
    least: u32,
}

impl Best {
    /// Nothing yet. A copy counts only if it is better than `held`, the one
    /// at the position before, by a margin.
    #[inline(always)]
    fn new(settings: &Settings, held: Copy) -> Self {
        let score = if held.len == 0 {
            settings.floor
        } else {
            held.score + settings.margin
        };
        let least = ((score - settings.short[0]).max(0) as u32 * settings.inverse) >> 20;
        let copy = Copy {
            score,
            ..Copy::default()
        };
        Self { copy, least }
    }

    /// The bits of the next 8 bytes that a better copy has to repeat: one
    /// more than `least`, and more than `least` of `self`.
    #[inline(always)]
    fn wanted(&self, least: u32) -> u64 {
        u64::MAX >> (56 - 8 * self.least.clamp(least, 7))
    }

    /// Takes a copy if it is better. Returns whether it is.
    #[inline(always)]
    fn take(&mut self, len: u32, distance: u32, score: i32) -> bool {
        let better = score > self.copy.score;
        if better {
            self.copy = Copy {
                len,
                word: 0,
                distance,
                score,
            };
            self.least = self.least.max(len);
        }
        better
    }
}

/// The search in the static dictionary, which stops when it finds too
/// little.
struct Words {
    /// No search from here on.
    end: u32,
    lookups: u32,
    found: u32,
}

impl Words {
    fn new(settings: &Settings, input: Input<'_>) -> Self {
        let end = u64::from(settings.words).saturating_sub(input.offset);
        Self {
            end: end.min(input.data.len() as u64) as u32,
            lookups: 0,
            found: 0,
        }
    }

    /// Replaces `best` with a better word that makes the bytes of `next`,
    /// if there is one. The first 8 of them are in `here`.
    #[inline(always)]
    fn search(&mut self, settings: &Settings, next: &[u8], here: u64, reach: u32, best: &mut Copy) {
        let forms = words::forms(here);
        if forms == 0 || self.lookups / 128 > self.found {
            return;
        }
        self.lookups += 1;
        let worth = |word: Word| settings.score(word.output, reach + word.beyond);
        if let Some(word) = words::find(next, forms, best.score, worth) {
            self.found += 1;
            *best = Copy {
                len: word.output,
                word: word.copy,
                distance: reach + word.beyond,
                score: worth(word),
            };
        }
    }
}

/// The length of the copy from `from` to `at`, whose first 8 bytes differ in
/// `differ`.
#[inline(always)]
fn length(data: &[u8], from: u32, at: u32, differ: u64) -> u32 {
    if differ == 0 {
        8 + common(data, from + 8, at + 8)
    } else {
        differ.trailing_zeros() / 8
    }
}

/// Enters the positions of `range`.
#[inline(always)]
fn enter<const N: usize>(rows: &mut View<'_, N, KEY>, data: &[u8], range: Range<u32>, base: u32) {
    for at in range {
        let place = rows.place(u64_at(data, at), base.wrapping_add(at));
        rows.enter(place);
    }
}
