//! Lazy parsing with [`Rows`].

use alloc::vec::Vec;

use super::Input;
use super::bytes::{common, u32_at, u64_at};
use super::rows::{READ, Rows, View};
use crate::brotli::encode::command::Command;
use crate::brotli::encode::level::Settings;
use crate::brotli::encode::parse::Recent;

#[derive(Clone, Debug)]
pub(super) struct Lazy<const N: usize> {
    rows: Rows<N>,
}

/// A copy that a command may have.
#[derive(Clone, Copy, Default)]
struct Copy {
    len: u32,
    distance: u32,
    score: i32,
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

    /// Enters the first `len` positions of `data` as far as they have the
    /// bytes of a hash behind them. Returns their number.
    pub(super) fn enter(&mut self, data: &[u8], len: u32, base: u32) -> u32 {
        let len = len.min((data.len() as u32 + 1).saturating_sub(READ));
        enter(&mut self.rows.view(), data, 0..len, base);
        len
    }

    pub(super) fn parse<const R: usize>(
        &mut self,
        settings: &Settings,
        input: Input<'_>,
        base: u32,
        commands: &mut Vec<Command>,
    ) -> u32 {
        let settings = *settings;
        let data = input.data;
        let end = data.len() as u32;
        // Behind this a hash has too few bytes.
        let stop = (end + 1).saturating_sub(READ);
        let rows = &mut self.rows.view();
        let mut recent = if input.first {
            Recent::STREAM
        } else {
            Recent::UNKNOWN
        };
        let mut short: [u32; R] = recent.distances();
        let mut at = input.start;
        // The literals since the last copy start here.
        let mut literals = at;
        // Behind this many literals the search gets sparse.
        let mut calm = at + settings.calm;
        let mut held = Copy::default();
        let mut waited = 0;
        while at < stop {
            let floor = if held.len == 0 {
                settings.floor
            } else {
                held.score + settings.margin
            };
            let here = u64_at(data, at);
            let place = rows.place(here, base.wrapping_add(at));
            let reach = at.min(input.window);
            let mut best = Copy {
                score: floor,
                ..Copy::default()
            };
            let mut least = (floor / settings.byte) as u32;
            for (code, &distance) in short.iter().enumerate() {
                // 0 wraps to a distance that is too far.
                if distance.wrapping_sub(1) >= reach {
                    continue;
                }
                let from = at - distance;
                let differ = u64_at(data, from) ^ here;
                if differ as u16 != 0 {
                    continue;
                }
                let len = if differ == 0 {
                    8 + common(data, from + 8, at + 8)
                } else {
                    differ.trailing_zeros() / 8
                };
                if len == 2 && code > 1 {
                    continue;
                }
                let score = settings.byte * len as i32 + settings.short[code];
                if score > best.score {
                    best = Copy {
                        len,
                        distance,
                        score,
                    };
                    least = least.max(len);
                }
            }
            if best.len < settings.nice {
                let mut tail = least.max(3) - 3;
                let mut want = u32_at(data, at + tail);
                for distance in rows.distances(place) {
                    if distance > reach {
                        break;
                    }
                    let from = at - distance;
                    if u32_at(data, from + tail) != want {
                        continue;
                    }
                    let differ = u64_at(data, from) ^ here;
                    let len = if differ == 0 {
                        8 + common(data, from + 8, at + 8)
                    } else {
                        differ.trailing_zeros() / 8
                    };
                    if len < 4 {
                        continue;
                    }
                    let score = settings.byte * len as i32 - settings.bit * distance.ilog2() as i32;
                    if score > best.score {
                        best = Copy {
                            len,
                            distance,
                            score,
                        };
                        if len >= settings.nice {
                            break;
                        }
                        tail = len - 3;
                        want = u32_at(data, at + tail);
                    }
                }
            }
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
            let code = recent.code(held.distance);
            if code != 0 {
                recent.push(held.distance);
                short = recent.distances();
            }
            commands.push(Command {
                insert: start - literals,
                copy: held.len,
                output: held.len,
                distance: code,
            });
            let next = start + held.len;
            let entered = if best.len != 0 { start + 1 } else { at };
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
        at.min(stop)
    }
}

/// Enters the positions of `range`.
#[inline(always)]
fn enter<const N: usize>(
    rows: &mut View<'_, N>,
    data: &[u8],
    range: core::ops::Range<u32>,
    base: u32,
) {
    for at in range {
        let place = rows.place(u64_at(data, at), base.wrapping_add(at));
        rows.enter(place);
    }
}
