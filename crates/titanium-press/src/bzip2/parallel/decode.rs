//! Decompression on several threads.
//!
//! No block needs another one, but only the end of a block tells where the
//! next one starts, at any bit. So the threads look for the 48 bits that
//! every block starts with ([`starts`]) and decode what follows them, ahead
//! of the [`Front`]. That is the serial decoder: all output before it is
//! certain. Where a block starts at the front and is as it has to be, the
//! front moves over it at once, which takes the same few steps for any
//! block, and what the block stands for gets its place in the output. Then
//! some thread writes it there.
//!
//! So a block counts only if the serial decoder gets to its start. The 48
//! bits may well stand elsewhere, for instance in the data of a block. And
//! whatever the front does not accept, such as a block with an error or
//! more output than the limit allows, is left to the serial decoder, which
//! goes on from the front after the threads have ended. So the output, the
//! errors and the limits are its own.
//!
//! What the threads find out ahead of the front only saves time. For input
//! that is made to waste time or memory there are three rules:
//!
//! - The block at the front comes before all others. If no thread has taken
//!   it, the next one that looks for work does, and it goes on only to those
//!   that follow it.
//! - No thread starts another block while too many wait for the front, or
//!   reads more input for one than an encoder makes of a block.
//! - Once more than a little work was in vain ([`IN_VAIN`]), nothing is
//!   decoded ahead any more, and the serial decoder goes on alone.

mod front;
mod state;

use alloc::vec;
use alloc::vec::Vec;
use core::mem;
use core::num::NonZeroUsize;
use core::ops::Range;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use front::{Front, Next, START_BITS, follows};
use state::{Ahead, Job, Shared};

use super::finder::starts;
use crate::bzip2::BLOCK_UNIT;
use crate::bzip2::decode::{
    Bits, Block, DecodeOptions, Left, Reader, decode_rest, decompress, measure,
};
use crate::deflate::DecodeError;
use crate::deflate::parallel::{lock, on_threads, zeroed};

/// `cargo fuzz` builds with `--cfg fuzzing`: then the work is cut so many
/// times finer, for the short streams that a fuzzer makes.
const FINER: usize = if cfg!(fuzzing) { 1 << 8 } else { 1 };
/// Shorter inputs are not worth a second thread.
const MIN_INPUT: usize = (1 << 16) / FINER;
/// The bytes of input that a thread searches at a time.
const PART: usize = (1 << 18) / FINER;
/// The longest text of a block, of whatever stream.
const MAX_LEN: usize = 9 * BLOCK_UNIT;
/// More bytes than an encoder makes of a block: a code of 20 bits for each
/// byte of the longest text, and what comes before them. There could be more
/// without end, as the lengths of the codes may go up and down.
const LONGEST: usize = MAX_LEN * 20 / 8 + (1 << 16);
/// The text that may wait for the front or to be written, for each thread:
/// two of the longest blocks.
const AHEAD: usize = 2 * MAX_LEN / FINER;
/// The memory of a thread besides the output, about: that of its decoder,
/// the text that may wait, and one that it may use again.
const MEMORY: usize = 1 << 24;
/// The work for a block is as many bytes as it has of input and of text, and
/// so many more for any block.
const WORK: usize = 1 << 8;
/// The work that may be in vain, for any length of the input: about that for
/// fifty places where a block seems to start but does not. By chance there is
/// one of them in 32 TiB.
const IN_VAIN: u64 = 1 << 14;
/// A thread takes short blocks for about so much work at a time. To hand out
/// each of them would take longer than to decode it.
const BATCH: u64 = 1 << 16;
/// The first block may be so many times longer or shorter than the others,
/// or stand for so much more or less. Room that is not used costs next to
/// nothing where the system hands out memory on demand. Too little of it
/// costs a copy of the output.
const SPREAD: u64 = 4;
/// The most room for the output, but for short inputs: so many times their
/// length.
const MAX_RATIO: u64 = 32;
const MIN_ROOM: u64 = 1 << 26;
/// The bytes that are copied at a time.
const PIECE: usize = 1 << 20;

/// Decodes a whole bzip2 input on up to `threads` threads, one of which is
/// the calling one.
///
/// The result, or the error, is the same as that of [`decompress`]. Every
/// block of the input can be decoded on another thread, whatever encoder
/// wrote it. So this saves time as long as there are more blocks than
/// threads. Most encoders make blocks of 900 000 bytes, or of more data if
/// it has long runs of equal bytes. A short input takes the time of one
/// thread. More threads than processors save no more time.
///
/// Very short blocks, of up to some hundred bytes, can take longer than on
/// one thread, up to about twice as long. Input that is made to waste time
/// can take longer by the time of a few blocks of 900 000 bytes. With more
/// threads than processors it is about as much again for each of them, and
/// up to about half of the time of one thread for the search.
///
/// Besides the output, each thread needs up to about 17 MB of memory. Unlike
/// [`decompress`], this reserves the room for the output at once, from a
/// guess: up to 32 times the length of the input, or 64 MiB, and at most the
/// output limit. That counts against systems that commit memory on
/// reservation. If the output is longer than the guess, it is copied once
/// more at the end and is in memory twice then.
///
/// # Errors
///
/// As [`decompress`].
pub fn decompress_parallel(
    input: &[u8],
    options: &DecodeOptions,
    threads: NonZeroUsize,
) -> Result<Vec<u8>, DecodeError> {
    if threads.get() > 1
        && input.len() >= MIN_INPUT
        && let Some(front) = Front::new(input)
        && let Some(plan) = Plan::new(input, options, &front, threads.get())
    {
        let decoder = Decoder {
            input,
            options,
            plan,
        };
        return decoder.decode(front);
    }
    decompress(input, options)
}

/// How the work is cut up.
#[derive(Clone, Copy, Debug)]
struct Plan {
    threads: usize,
    /// The bytes of input that a thread searches at a time.
    part: usize,
    /// No thread starts another block ahead of the front while so many bytes
    /// wait for it or to be written.
    ahead: usize,
    /// The room for the output.
    room: usize,
    /// The work that may be in vain.
    in_vain: u64,
}

impl Plan {
    /// The plan for an input whose first block starts at the front, or
    /// `None` if no other block seems to follow it soon.
    fn new(input: &[u8], options: &DecodeOptions, front: &Front, threads: usize) -> Option<Self> {
        let from = (front.bit / 8) as usize + 1;
        let next = starts(input, from..from.saturating_add(LONGEST)).next()?;
        let bits = 8 * input.len() as u64 - front.bit;
        let blocks = bits / (next - front.bit) + 1;
        let guess = blocks.saturating_mul(SPREAD * front.max_len as u64);
        // Neither of them proves anything about the rest of the input.
        let most = (input.len() as u64).saturating_mul(MAX_RATIO).max(MIN_ROOM);
        let most = options.max_output.map_or(most, |max| max.min(most));
        let threads = usize::try_from(blocks * SPREAD).map_or(threads, |most| most.min(threads));
        Some(Self {
            threads,
            part: PART,
            ahead: threads.saturating_mul(AHEAD),
            room: usize::try_from(guess.min(most)).unwrap_or(usize::MAX),
            in_vain: IN_VAIN,
        })
    }
}

/// What a thread does next.
enum Work<'o> {
    Write(Job<'o>),
    /// It decodes what starts at these bits: at the first one in any case,
    /// at the others as far as [`Decoder::read_some`] goes.
    Decode(Vec<u64>),
    /// It searches these bytes.
    Search(Range<usize>),
    Nothing,
}

struct Decoder<'i> {
    input: &'i [u8],
    options: &'i DecodeOptions,
    plan: Plan,
}

impl Decoder<'_> {
    fn decode(&self, front: Front) -> Result<Vec<u8>, DecodeError> {
        let Plan { threads, room, .. } = self.plan;
        let mut output = zeroed(room, threads.saturating_mul(MEMORY));
        // A thread takes only one block at first.
        let shared = Mutex::new(Shared::new(front, &mut output, BATCH));
        let wake = Condvar::new();
        on_threads(threads, || self.work(&shared, &wake));

        let shared = shared.into_inner().unwrap_or_else(PoisonError::into_inner);
        let (front, end, alone) = (shared.front, shared.end, shared.alone);
        let left = shared.rest.len();
        output.truncate(output.len() - left);
        let mut output = join(output, alone, threads);
        if end != Some(Next::End) {
            let (reader, pos) = Reader::at(self.input, front.bit, front.max_len, front.checksum);
            decode_rest(reader, self.input, pos, &mut output, self.options)?;
        }
        output.shrink_to_fit();
        Ok(output)
    }

    /// What each thread does until the front does not go on.
    fn work<'o>(&self, shared: &Mutex<Shared<'o>>, wake: &Condvar) {
        // If a thread panics, the others would wait for it forever.
        let alarm = Alarm { shared, wake };
        let mut block = Block::new();
        let mut spare = Vec::new();
        let mut reach = 1;
        let mut state = lock(shared);
        loop {
            match self.next_work(&mut state, reach) {
                Work::Write(job) => {
                    self.release(state, wake);
                    let written = job.run(&mut spare);
                    state = lock(shared);
                    state.written(written);
                }
                Work::Decode(places) => {
                    self.release(state, wake);
                    let found = self.read_some(&places, &mut block, &mut spare);
                    // So to give places back takes no more time than to
                    // decode some.
                    reach = 2 * found.len();
                    state = lock(shared);
                    state.note(places, found);
                    state.advance(self.input, self.options, self.plan.part);
                }
                Work::Search(range) => {
                    self.release(state, wake);
                    let places = starts(self.input, range).collect();
                    state = lock(shared);
                    state.open.add(places);
                }
                Work::Nothing if state.end.is_some() => break,
                Work::Nothing => {
                    state.idle += 1;
                    state = wake.wait(state).unwrap_or_else(PoisonError::into_inner);
                    state.idle -= 1;
                }
            }
        }
        // The others may wait for more work, which does not come.
        wake.notify_all();
        mem::forget(alarm);
    }

    /// Takes what a thread does next, with at most `reach` places.
    fn next_work<'o>(&self, state: &mut Shared<'o>, reach: usize) -> Work<'o> {
        // This gives memory back, and the output is needed in any case.
        if let Some(job) = state.jobs.pop_front() {
            return Work::Write(job);
        }
        if state.end.is_some() {
            return Work::Nothing;
        }
        let front = state.front.bit;
        let is_in_vain = state.is_in_vain(self.plan.in_vain);
        if is_in_vain && state.is_front_open() {
            state.stop(Next::Unknown);
            return Work::Nothing;
        }
        let mut places = Vec::new();
        // For a fuzzer it comes last (see [`Open::next`]).
        if !cfg!(fuzzing) && state.take(front) {
            places.push(front);
        }
        if !is_in_vain && state.waiting() < self.plan.ahead {
            let most = (BATCH / state.average).clamp(1, reach as u64) as usize;
            while places.len() < most
                && let Some(place) = state.open.next()
            {
                if state.take(place) {
                    places.push(place);
                }
            }
            if cfg!(fuzzing) {
                // They were taken from the end.
                places.reverse();
            }
            let from = state.part.saturating_mul(self.plan.part);
            if places.is_empty() && from < self.input.len() {
                state.part += 1;
                return Work::Search(from..from.saturating_add(self.plan.part));
            }
        }
        if places.is_empty() && state.take(front) {
            places.push(front);
        }
        if places.is_empty() {
            return Work::Nothing;
        }
        Work::Decode(places)
    }

    /// Lets go of the lock and wakes as many of the threads that wait as
    /// there is more work for.
    fn release(&self, state: MutexGuard<'_, Shared<'_>>, wake: &Condvar) {
        let idle = state.idle;
        if idle == 0 {
            return;
        }
        let parts = self.input.len().div_ceil(self.plan.part);
        let ahead = state.open.count + parts.saturating_sub(state.part);
        // About so many more blocks may be started.
        let room = self.plan.ahead.saturating_sub(state.waiting());
        let room = room.div_ceil(MAX_LEN);
        let is_next = state.is_front_open();
        let work = state.jobs.len() + ahead.min(room).max(is_next.into());
        drop(state);
        if idle <= work {
            wake.notify_all();
        } else {
            (0..work).for_each(|_| wake.notify_one());
        }
    }

    /// Decodes what starts at the first of `places`. Goes on to the next one
    /// only from a block that it follows, and as long as this has not taken
    /// the work that a thread does at a time. So a block waits for at most
    /// one place where there is none, such as a start in the data of a block:
    /// the first one.
    fn read_some(
        &self,
        places: &[u64],
        block: &mut Block,
        spare: &mut Vec<u8>,
    ) -> Vec<Result<Ahead, u64>> {
        let mut work = 0;
        let mut found: Vec<Result<Ahead, u64>> = Vec::new();
        for &start in places {
            match found.last() {
                None => {}
                Some(Ok(last)) if work < BATCH && follows(self.input, last.end, start) => {}
                Some(_) => break,
            }
            let result = self.read(start, block, spare);
            work += result.as_ref().map_or(0, |ahead| ahead.work);
            found.push(result);
        }
        found
    }

    /// Decodes what starts at the bit `start` with the memory of `block` and
    /// `spare`. Returns the work in vain if it is no block or has an error.
    fn read(&self, start: u64, block: &mut Block, spare: &mut Vec<u8>) -> Result<Ahead, u64> {
        let (left, pos) = Left::at(self.input, start + START_BITS);
        let end = self.input.len().min(pos + LONGEST);
        let mut bits = Bits::new(&self.input[pos..end], left);
        block.start();
        // The level of the stream is not known here.
        let result = block.read(&mut bits, MAX_LEN);
        let work = (WORK + bits.consumed()) as u64;
        if result.is_err() {
            return Err(work);
        }
        let text = block.take_text(spare);
        Ok(Ahead {
            data: measure(&text),
            checksum: block.checksum(),
            end: 8 * pos as u64 + bits.position(),
            work: work + text.len() as u64,
            text,
        })
    }
}

/// Ends the work of all threads if it is dropped: one of them panics then.
struct Alarm<'s, 'o> {
    shared: &'s Mutex<Shared<'o>>,
    wake: &'s Condvar,
}

impl Drop for Alarm<'_, '_> {
    fn drop(&mut self) {
        let mut state = lock(self.shared);
        // The panic goes on to the caller, who never sees what comes out.
        state.end = Some(Next::Unknown);
        state.jobs.clear();
        self.wake.notify_all();
    }
}

/// The whole output: `output`, then the pieces that found no room there.
fn join(output: Vec<u8>, alone: Vec<Vec<u8>>, threads: usize) -> Vec<u8> {
    if alone.is_empty() {
        return output;
    }
    let pieces = || core::iter::once(&output).chain(&alone);
    let mut all = vec![0; pieces().map(Vec::len).sum()];
    let mut rest = &mut all[..];
    let mut copies = Vec::new();
    for bytes in pieces().flat_map(|piece| piece.chunks(PIECE)) {
        let (place, later) = rest.split_at_mut(bytes.len());
        copies.push((place, bytes));
        rest = later;
    }
    let copies = Mutex::new(copies);
    on_threads(threads, || {
        loop {
            let Some((place, bytes)) = lock(&copies).pop() else {
                break;
            };
            place.copy_from_slice(bytes);
        }
    });
    all
}

#[cfg(test)]
mod tests;
