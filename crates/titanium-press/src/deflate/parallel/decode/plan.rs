//! How the work is cut up, and how much room the output gets.

use alloc::vec;
use alloc::vec::Vec;

use crate::deflate::{Expect, RESERVE_CAP};

/// `cargo fuzz` builds with `--cfg fuzzing`: then the work is cut so many
/// times finer, for the short streams that a fuzzer makes.
const FINER: usize = if cfg!(fuzzing) { 1 << 8 } else { 1 };
/// Shorter inputs are not worth a second thread.
pub(super) const MIN_INPUT: usize = (1 << 18) / FINER;
/// The least output that is worth a thread.
pub(super) const MIN_SHARE: usize = (1 << 18) / FINER;
/// The output that the calling thread decodes before the others start, up
/// to the end of a block. It tells how well the data compresses.
pub(super) const HEAD: usize = (1 << 15) / FINER;
/// The most output of a run: this, or the other one for each thread.
pub(super) const RUN: usize = (1 << 18) / FINER;
pub(super) const RUN_PER_THREAD: usize = (1 << 13) / FINER;
/// The output of a part, about: this, or the other one for each thread.
pub(super) const PART: usize = (1 << 19) / FINER;
pub(super) const PART_PER_THREAD: usize = (1 << 14) / FINER;
/// The parts whose output may wait to be filled in, for each thread.
const AHEAD: usize = 2;
/// The most output that the front decodes at once.
pub(super) const PIECE: usize = (1 << 20) / FINER;
/// The start of a stream may compress so many times better or worse than
/// all of it. Room that is not used costs next to nothing where the system
/// hands out memory on demand. Too little of it costs a copy of the output.
const SPREAD: u64 = 4;

/// How the work is cut up.
#[derive(Clone, Copy, Debug)]
pub(super) struct Plan {
    pub(super) threads: usize,
    /// The output of a part, about.
    pub(super) part: usize,
    /// The most output of a run.
    pub(super) run: usize,
    /// No run starts while so many wait to be filled in.
    pub(super) ahead: usize,
    /// The most output that the front decodes at once.
    pub(super) piece: usize,
}

impl Plan {
    /// The plan for about `output` bytes.
    pub(super) fn new(output: usize, threads: usize) -> Self {
        let threads = threads.min(output / MIN_SHARE).max(1);
        let run = RUN.max(threads.saturating_mul(RUN_PER_THREAD));
        let part = PART.max(threads.saturating_mul(PART_PER_THREAD));
        Self {
            threads,
            part,
            run,
            ahead: threads * AHEAD * (part / run),
            piece: PIECE,
        }
    }

    /// More memory than the threads need besides the output: that of
    /// about 13 runs for each of them, in two planes, and a stack.
    pub(super) fn memory(&self) -> usize {
        self.threads.saturating_mul(self.run).saturating_mul(64)
    }
}

/// Guesses the size of the output of `len` bytes of input, which starts
/// with the output `sample.1` from the input `sample.0`. Returns the likely
/// size and the room to allocate.
pub(super) fn guess_size(len: usize, expect: Expect, sample: (usize, usize)) -> (usize, usize) {
    let len = len as u64;
    let guess = u128::from(len) * sample.1 as u128 / sample.0.max(1) as u128;
    let guess = u64::try_from(guess).unwrap_or(u64::MAX).min(1 << 60);
    let claim = match expect {
        // A claim is the size modulo 2^32.
        Expect::Claimed(size) => {
            let wraps = (guess + (1 << 31)).saturating_sub(size) >> 32;
            size + (wraps << 32)
        }
        _ => 0,
    };
    let (size, room) = if claim / SPREAD <= guess && guess / SPREAD <= claim {
        (claim, claim)
    } else {
        // The claim or the start of the stream is misleading.
        (guess, claim.max(guess * SPREAD))
    };
    // Neither of them proves anything about the rest of the stream.
    let most = len.saturating_mul(32).max(RESERVE_CAP as u64);
    let to_usize = |size: u64| usize::try_from(size).unwrap_or(usize::MAX);
    (to_usize(size.min(most)), to_usize(room.min(most)))
}

/// A zeroed vector of `size` bytes, or less if the system does not have
/// that many and `besides` more. Nothing is written here where it hands
/// out zeroed pages on demand.
pub(super) fn zeroed(mut size: usize, besides: usize) -> Vec<u8> {
    // The size is a guess: that must not end the program, as a failed
    // allocation of `vec!` would.
    while size > RESERVE_CAP {
        let mut probe = Vec::<u8>::new();
        let result = probe.try_reserve_exact(size.saturating_add(besides));
        // Keeps the compiler from leaving the allocation out.
        core::hint::black_box(&probe);
        if result.is_ok() {
            break;
        }
        size /= 2;
    }
    vec![0; size]
}
