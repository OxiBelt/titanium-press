//! Greedy parsing with the positions of a grid.
//!
//! Each `G`th position of the stream enters the table, whatever the parse
//! does, and each hash keeps only the latest. A copy that starts between
//! two positions of the grid is found up to `G - 1` bytes later and then
//! extended to the front.

use alloc::vec::Vec;

use super::Input;
use super::bytes::{common, common_before, u32_at, u64_at};
use super::rows::{READ, Rows, View};
use super::worth::{FLOOR, Words};
use crate::brotli::encode::command::Command;
use crate::brotli::encode::level::Settings;
use crate::brotli::encode::parse::{Copy, Recent};

#[derive(Clone, Debug)]
pub(super) struct Grid<const K: usize> {
    table: Rows<1, K>,
}

impl<const K: usize> Grid<K> {
    pub(super) fn new(settings: &Settings, len_hint: Option<usize>) -> Self {
        let table = Rows::new(Self::bits(settings, len_hint));
        Self { table }
    }

    /// Prepares for a stream of another length. Returns whether the table
    /// is empty; if not, all that it has must be in front of the stream.
    pub(super) fn reset(&mut self, settings: &Settings, len_hint: Option<usize>) -> bool {
        self.table.resize(Self::bits(settings, len_hint))
    }

    fn bits(settings: &Settings, len_hint: Option<usize>) -> u32 {
        let len = len_hint.unwrap_or(usize::MAX);
        settings.row_bits.min(len.max(256).ilog2())
    }

    pub(super) fn sweep(&mut self, position: u32, window: u32) {
        self.table.sweep(position, window);
    }

    /// Appends the commands of a segment. The positions in front of
    /// `entered` are in the table as far as they are on the grid. Returns
    /// the first one that is not at the end.
    pub(super) fn parse<const G: u32>(
        &mut self,
        settings: &Settings,
        input: Input<'_>,
        entered: u32,
        commands: &mut Vec<Command>,
    ) -> u32 {
        let settings = *settings;
        let data = input.data;
        let base = input.base;
        let end = data.len() as u32;
        // Behind this a hash has too few bytes.
        let stop = (end + 1).saturating_sub(READ);
        let table = &mut self.table.view();
        let mut recent = Recent::new(input.offset + u64::from(input.start));
        let mut last = recent.last();
        let mut words = Words::new(&settings, input);
        // The next position of the grid.
        let ahead = (input.offset + u64::from(entered)) % u64::from(G);
        let mut next = entered + (G - ahead as u32) % G;
        let mut at = input.start;
        // The literals since the last copy start here.
        let mut literals = at;
        while at < stop {
            next = enter::<G, K>(table, data, next, at, base);
            let here = u64_at(data, at);
            let place = table.place(here, base.wrapping_add(at));
            let reach = at.min(input.window);
            let mut distance = last;
            let repeats = |distance: u32| {
                distance.wrapping_sub(1) < reach && u32_at(data, at - distance) == here as u32
            };
            let found = repeats(distance) || {
                distance = table.newest(place);
                repeats(distance)
            };
            if next == at {
                table.enter(place);
                next += G;
            }
            if !found {
                if at < words.end {
                    let mut word = Copy {
                        score: FLOOR,
                        ..Copy::default()
                    };
                    words.search(&data[at as usize..], here, reach, &mut word);
                    if word.len != 0 {
                        commands.push(recent.command(at - literals, word));
                        at += word.len;
                        literals = at;
                        continue;
                    }
                }
                at += 1 + ((at - literals) >> settings.calm);
                continue;
            }
            let from = at - distance;
            let back = common_before(data, from, at, at - literals);
            let len = back + 4 + common(data, from + 4, at + 4);
            at -= back;
            let copy = Copy {
                len,
                distance,
                ..Copy::default()
            };
            commands.push(recent.command(at - literals, copy));
            last = distance;
            at += len;
            literals = at;
        }
        next = enter::<G, K>(table, data, next, stop, base);
        if literals < end {
            commands.push(Command {
                insert: end - literals,
                ..Command::default()
            });
        }
        next.min(stop).max(entered)
    }
}

/// Enters the positions of the grid from `next` to `end`. Returns the next
/// one.
#[inline(always)]
fn enter<const G: u32, const K: usize>(
    table: &mut View<'_, 1, K>,
    data: &[u8],
    mut next: u32,
    end: u32,
    base: u32,
) -> u32 {
    while next < end {
        let place = table.place(u64_at(data, next), base.wrapping_add(next));
        table.enter(place);
        next += G;
    }
    next
}
