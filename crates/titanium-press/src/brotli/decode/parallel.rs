//! Decoding on several threads.
//!
//! The encoder divides long inputs into stripes, with a [`Marker`] behind
//! each of them, and no copy goes back over the start of a stripe. So the
//! threads take the stripes in order, and each one is decoded from its start
//! on, straight to its place in the output.
//!
//! There, a decoder knows less than one that has decoded everything in
//! front of it. It has the size of the window, and from the marker its
//! position and the last two bytes, which the codes of the first literals
//! can depend on. It has neither the rest of the output in front of it nor
//! the last distances, and a stripe that needs them fails. Nothing else
//! outlives a meta-block.
//!
//! So one stripe after the other is what the serial decoder makes of the
//! same input if none has failed, if each one has filled its place and used
//! all of its input, if the stream ends with the last one and not before,
//! and if the two bytes in front of each are the right ones.
//! In every other case the serial decoder decodes the whole stream. So the
//! markers decide how long it takes, but never what the result is.

use alloc::vec;
use alloc::vec::Vec;
use core::hint::black_box;
use core::num::NonZeroUsize;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use super::core::{Core, Missing, Output};
#[cfg(test)]
use super::decompress;
use super::{DecodeOptions, empty_window, with_prefix};
use crate::brotli::marker::Marker;
use crate::deflate::parallel::{lock, on_threads};
use crate::deflate::{DecodeError, Status};
use crate::dictionary::Dictionary;

/// The least output of a stripe, but for the last one. So there are not too
/// many of them. The encoder makes shorter ones for a fuzzer.
const MIN_STRIPE: usize = if cfg!(fuzzing) { 1 << 10 } else { 1 << 20 };
/// A stream that claims to decode to more than so many times its length is
/// left to one thread: nearly all it does is to copy the same bytes, and
/// the claim may be wrong.
const MAX_RATIO: usize = 1024;
/// After so much output or input, a thread looks whether another one has
/// failed.
const OUTPUT_STEP: usize = MIN_STRIPE;
const INPUT_STEP: usize = MIN_STRIPE / 16;

/// Decodes a whole Brotli stream on up to `threads` threads, one of which
/// is the calling one.
///
/// The result, or the error, is the same as that of [`super::decompress`]. Only
/// streams of the encoder of this crate can be decoded faster than by one
/// thread, and only long ones: one thread decodes a [stripe], and a stream
/// has one for each 16 to 64 MiB of output, which depends on the level.
/// Other streams take the time of one thread. One that is made to look
/// like the first kind can take twice as long. More threads than processors
/// save no more time.
///
/// Unlike [`super::decompress`], the threads reserve the room for the output at
/// once if there is more than one stripe: as much as the stream says, up to
/// 1024 times its length and the output limit. That counts against systems
/// that commit memory on reservation.
///
/// ```
/// use std::thread::available_parallelism;
/// use titanium_press::brotli::{
///     DecodeOptions, Level, compress, decompress_parallel,
/// };
///
/// let input = b"hello, hello ".repeat(200_000);
/// let stream = compress(&input, Level::FASTEST);
/// let threads = available_parallelism()?;
/// let output = decompress_parallel(&stream, &DecodeOptions::default(), threads);
/// assert!(output == Ok(input));
/// # Ok::<(), std::io::Error>(())
/// ```
///
/// # Errors
///
/// As [`super::decompress`].
///
/// [stripe]: crate::brotli::Encoder#stripes
pub fn decompress_parallel(
    input: &[u8],
    options: &DecodeOptions,
    threads: NonZeroUsize,
) -> Result<Vec<u8>, DecodeError> {
    parallel_with_prefix(input, options, threads, None)
}

pub(crate) fn parallel_with_prefix(
    input: &[u8],
    options: &DecodeOptions,
    threads: NonZeroUsize,
    prefix: Option<&Dictionary>,
) -> Result<Vec<u8>, DecodeError> {
    let limit = options
        .max_output
        .map_or(usize::MAX, |max| usize::try_from(max).unwrap_or(usize::MAX));
    if threads.get() > 1
        && let Some(stripes) = find_stripes(input, limit, MIN_STRIPE)
        && let Some(output) = decode_stripes(input, &stripes, threads, prefix)
    {
        return Ok(output);
    }
    with_prefix(input, options, prefix)
}

/// A part of the stream that a thread can decode on its own.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stripe {
    /// Where it is in the stream, with the marker behind it. For the last
    /// one, this is everything up to the end of the input.
    input: Range<usize>,
    /// Its place in the output.
    output: Range<usize>,
    /// The two bytes in front of that.
    before: [u8; 2],
}

/// Finds the stripes of a stream from its markers. `None` if there is only
/// one, if the markers do not fit together, if the output would be longer
/// than `limit`, or if a stripe but the last one makes less than `min_len`
/// bytes.
fn find_stripes(input: &[u8], limit: usize, min_len: usize) -> Option<Vec<Stripe>> {
    // Behind the last marker is an empty meta-block in one byte.
    let mut end = input.len().checked_sub(1)?;
    let mut marker = Marker::at_end(&input[..end])?;
    let len = usize::try_from(marker.position).ok()?;
    if len > limit || len / MAX_RATIO > input.len() {
        return None;
    }
    let mut stripes = Vec::new();
    loop {
        let start = end.checked_sub(marker.stripe as usize)?;
        let front = if start == 0 {
            Marker::START
        } else {
            Marker::at_end(&input[..start])?
        };
        let output = usize::try_from(front.position).ok()?..marker.position as usize;
        let is_last = stripes.is_empty();
        if output.start > output.end || (!is_last && output.len() < min_len) {
            return None;
        }
        stripes.push(Stripe {
            input: start..if is_last { input.len() } else { end },
            output,
            before: front.before,
        });
        if start == 0 {
            break;
        }
        (end, marker) = (start, front);
    }
    stripes.reverse();
    (stripes.len() > 1).then_some(stripes)
}

/// Decodes all stripes of a stream. `None` if this does not give what the
/// serial decoder makes of the stream, or if there is not enough memory.
fn decode_stripes(
    input: &[u8],
    stripes: &[Stripe],
    threads: NonZeroUsize,
    prefix: Option<&Dictionary>,
) -> Option<Vec<u8>> {
    let window = Core::window_of(input)?;
    let mut output = zeroed(stripes.last()?.output.end)?;
    let failed = AtomicBool::new(false);
    let mut rest = output.as_mut_slice();
    let places = Mutex::new(stripes.iter().map(|stripe| {
        let (place, behind) = core::mem::take(&mut rest).split_at_mut(stripe.output.len());
        rest = behind;
        (stripe, place)
    }));
    on_threads(threads.get().min(stripes.len()), || {
        let mut core = Core::new();
        while !failed.load(Ordering::Relaxed) {
            let Some((stripe, place)) = lock(&places).next() else {
                break;
            };
            if !decode_stripe(&mut core, input, window, stripe, place, &failed, prefix) {
                failed.store(true, Ordering::Relaxed);
            }
        }
    });
    let follows = |stripe: &Stripe| {
        stripe.output.start == 0 || output[..stripe.output.start].ends_with(&stripe.before)
    };
    (!failed.into_inner() && stripes.iter().all(follows)).then_some(output)
}

/// Decodes a stripe of the stream `input` to its `place` in the output.
/// Returns whether that filled the place and took all of the input, up to
/// where the next stripe starts, or up to the end of the stream if there is
/// none. Gives up if another one has `failed`.
fn decode_stripe(
    core: &mut Core,
    input: &[u8],
    window: usize,
    stripe: &Stripe,
    place: &mut [u8],
    failed: &AtomicBool,
    prefix: Option<&Dictionary>,
) -> bool {
    let is_last = stripe.input.end == input.len();
    let input = &input[stripe.input.clone()];
    if stripe.output.start == 0 {
        core.reset();
    } else {
        core.start_inside(window);
    }
    let missing = Missing {
        len: stripe.output.start,
        last_two: stripe.before,
    };
    let older = empty_window();
    let (mut consumed, mut written) = (0, 0);
    while !failed.load(Ordering::Relaxed) {
        let given = input.len().min(consumed + INPUT_STEP);
        let room = place.len().min(written + OUTPUT_STEP);
        let mut output = Output {
            bytes: &mut place[..room],
            at: written,
            window: &older,
            missing,
            prefix,
        };
        let Ok(status) = core.run(&input[..given], &mut consumed, &mut output) else {
            return false;
        };
        written = output.at;
        let is_full = written == place.len();
        match status {
            Status::NeedsOutput if is_full => return false,
            Status::NeedsOutput => {}
            Status::NeedsInput if given < input.len() => {}
            Status::NeedsInput => return is_full && !is_last && core.is_between_blocks(),
            Status::Done => return is_full && is_last && consumed == input.len(),
        }
    }
    false
}

/// So many zeros, or `None` if there is not enough memory. The number comes
/// from the stream, so this must not end the program, as a failed allocation
/// of `vec!` would.
fn zeroed(len: usize) -> Option<Vec<u8>> {
    let mut probe = Vec::<u8>::new();
    let result = probe.try_reserve_exact(len);
    // Keeps the compiler from leaving the allocation out.
    black_box(&probe);
    drop(probe);
    result.ok().map(|()| vec![0; len])
}

#[cfg(test)]
mod tests;
