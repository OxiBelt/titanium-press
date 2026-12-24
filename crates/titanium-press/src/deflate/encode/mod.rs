//! The raw DEFLATE encoder (RFC 1951).
//!
//! Level 0 writes stored blocks. Levels 1 to 9 find matches in a window
//! of the last 32 KiB of input ([`window`]): level 1 with a hash table
//! ([`fast`]), levels 2 to 9 with hash chains ([`chain`]). They collect
//! the matches of up to [`window::BLOCK_BYTES`] of input per block and
//! emit each block as the smallest of a stored, fixed-code or
//! dynamic-code block ([`block`]), with length-limited Huffman codes
//! ([`huffman`]).

mod block;
mod chain;
mod codes;
mod fast;
pub(crate) mod huffman;
mod level;
mod ring;
mod window;
pub(crate) mod writer;

use alloc::boxed::Box;
use alloc::vec::Vec;
#[cfg(feature = "std")]
use core::num::NonZeroUsize;

pub(crate) use huffman::build_lengths;
pub use level::Level;

use block::{MAX_STORED, write_stored};
use chain::Chain;
use fast::Fast;
use level::Strategy;
use window::Stream;
use writer::BitWriter;

#[cfg(feature = "std")]
use super::parallel;

/// A streaming raw DEFLATE encoder.
///
/// [`Deflater::write`] takes input in pieces of any size and appends the
/// compressed bytes completed so far. The output depends only on the
/// input and the level, never on how the input is split between calls,
/// unless [`Deflater::flush`] is called. [`Deflater::finish`] ends the
/// stream with the final block. Memory use is bounded (about 640 KiB,
/// or 320 KiB at level 1) whatever the input size.
///
/// ```
/// use titanium_press::deflate::{Deflater, Level, deflate};
///
/// let mut out = Vec::new();
/// let mut deflater = Deflater::new(Level::DEFAULT);
/// deflater.write(b"hello, ", &mut out);
/// deflater.write(b"hello, hello", &mut out);
/// assert_eq!(deflater.total_in(), 19);
/// deflater.finish(&mut out);
/// assert_eq!(out, deflate(b"hello, hello, hello", Level::DEFAULT));
/// ```
///
/// # Segments
///
/// At levels 1 to 9 the encoder starts over after every
/// [`Deflater::SEGMENT_LEN`] bytes of input, once more input follows: it
/// flushes and keeps only the last 32 KiB. Level 0 does not. So several
/// encoders of one of these levels can compress a long input at the same
/// time, each one some consecutive segments. Their outputs, joined in
/// order, are the output of a single encoder that is never told to flush,
/// when
///
/// - the first starts as the single one would, and each other one from the
///   32 KiB of input before its segments ([`Deflater::for_segment`]);
/// - each but the last ends with one [`Deflater::flush`];
/// - the last has at least one byte of input and ends with
///   [`Deflater::finish`].
///
/// ```
/// use titanium_press::deflate::{Deflater, Level, deflate};
///
/// let input = b"hello, hello ".repeat(100_000);
/// let (first, rest) = input.split_at(Deflater::SEGMENT_LEN);
///
/// let mut out = Vec::new();
/// let mut deflater = Deflater::new(Level::DEFAULT);
/// deflater.write(first, &mut out);
/// deflater.flush(&mut out);
///
/// // Nothing here needs the first encoder: both could run at once.
/// let mut deflater = Deflater::for_segment(Level::DEFAULT, first);
/// deflater.write(rest, &mut out);
/// deflater.finish(&mut out);
/// assert!(out == deflate(&input, Level::DEFAULT));
/// ```
#[derive(Clone)]
pub struct Deflater {
    writer: BitWriter,
    engine: Engine,
    total_in: u64,
}

#[derive(Clone, Debug)]
enum Engine {
    /// Level 0: the input of the current stored block, at most
    /// [`MAX_STORED`] bytes.
    Stored(Vec<u8>),
    /// Level 1.
    Fast(Box<Stream<Fast>>),
    /// Levels 2 to 9.
    Chain(Box<Stream<Chain>>),
}

impl core::fmt::Debug for Deflater {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Deflater")
            .field("total_in", &self.total_in)
            .finish_non_exhaustive()
    }
}

impl Deflater {
    /// The bytes of input after which the encoder starts over at levels 1
    /// to 9, so that another one can [start there](Deflater#segments):
    /// 1 MiB. A preset dictionary does not count. Like the output, it may
    /// change in a later version.
    pub const SEGMENT_LEN: usize = window::SEGMENT_LEN;

    /// An encoder at `level`.
    #[must_use]
    pub fn new(level: Level) -> Self {
        let config = level.config();
        let engine = match config.strategy {
            Strategy::Stored => Engine::Stored(Vec::new()),
            Strategy::Fast => Engine::Fast(Box::new(Stream::new(Fast::new()))),
            Strategy::Greedy | Strategy::Lazy => {
                Engine::Chain(Box::new(Stream::new(Chain::new(config))))
            }
        };
        Self {
            writer: BitWriter::new(),
            engine,
            total_in: 0,
        }
    }

    /// An encoder at `level` whose window starts with `dictionary`, a
    /// preset dictionary the decoder must know as well. Only the last
    /// 32 768 bytes can be matched; level 0 ignores the dictionary.
    #[must_use]
    pub fn with_dictionary(level: Level, dictionary: &[u8]) -> Self {
        let mut deflater = Self::new(level);
        match &mut deflater.engine {
            Engine::Fast(fast) => fast.set_dictionary(dictionary),
            Engine::Chain(chain) => chain.set_dictionary(dictionary),
            Engine::Stored(_) => {}
        }
        deflater
    }

    /// An encoder at `level` for input that follows `before`, in the state
    /// of an encoder that starts over between them
    /// ([segments](Deflater#segments)). Only the last 32 768 bytes of
    /// `before` count, and level 0 ignores them all.
    ///
    /// The decoder must know the last 32 768 bytes of `before` when it gets
    /// here, as after a preset dictionary. In contrast to
    /// [`Deflater::with_dictionary`], the encoder also predicts from their
    /// end which matches are worth taking. That takes some tens of
    /// microseconds and pays off in long inputs. With fewer bytes, both are
    /// the same.
    #[must_use]
    pub fn for_segment(level: Level, before: &[u8]) -> Self {
        let mut deflater = Self::new(level);
        match &mut deflater.engine {
            Engine::Fast(fast) => fast.set_segment(before),
            Engine::Chain(chain) => chain.set_segment(before),
            Engine::Stored(_) => {}
        }
        deflater
    }

    /// After a [`Deflater::flush`], starts over as
    /// [`Deflater::for_segment`] does, with the same allocations.
    #[cfg(feature = "std")]
    pub(super) fn restart(&mut self, before: &[u8]) {
        match &mut self.engine {
            Engine::Fast(fast) => {
                fast.reset();
                fast.set_segment(before);
            }
            Engine::Chain(chain) => {
                chain.reset();
                chain.set_segment(before);
            }
            Engine::Stored(_) => {}
        }
        self.total_in = 0;
    }

    /// Whether the encoder has allocations to use again: all but level 0.
    #[cfg(feature = "tokio")]
    pub(crate) const fn has_tables(&self) -> bool {
        !matches!(self.engine, Engine::Stored(_))
    }

    /// Whether an encoder at `level` can use allocations of this one.
    #[cfg(feature = "tokio")]
    pub(crate) fn has_tables_for(&self, level: Level) -> bool {
        match (&self.engine, level.config().strategy) {
            (Engine::Fast(_), Strategy::Fast)
            | (Engine::Chain(_), Strategy::Greedy | Strategy::Lazy) => true,
            (Engine::Stored(_) | Engine::Fast(_) | Engine::Chain(_), _) => false,
        }
    }

    /// Starts over at any point as a new encoder at `level`, with the same
    /// allocations where that level can use them.
    #[cfg(feature = "tokio")]
    pub(crate) fn reset(&mut self, level: Level) {
        let config = level.config();
        match (&mut self.engine, config.strategy) {
            (Engine::Stored(pending), Strategy::Stored) => pending.clear(),
            (Engine::Fast(fast), Strategy::Fast) => fast.reset(),
            (Engine::Chain(chain), Strategy::Greedy | Strategy::Lazy) => {
                chain.reset();
                chain.parser_mut().set_config(config);
            }
            _ => *self = Self::new(level),
        }
        self.writer = BitWriter::new();
        self.total_in = 0;
    }

    /// Compresses `input`, appending the compressed bytes completed so far
    /// to `output`. Some input may stay buffered until a later call.
    pub fn write(&mut self, input: &[u8], output: &mut Vec<u8>) {
        self.total_in += input.len() as u64;
        match &mut self.engine {
            Engine::Fast(fast) => fast.write(input, &mut self.writer, output),
            Engine::Chain(chain) => chain.write(input, &mut self.writer, output),
            Engine::Stored(pending) => {
                write_level0(pending, input, &mut self.writer, output);
            }
        }
    }

    /// Emits all input so far, followed by an empty stored block, so that
    /// `output` ends on a byte boundary and a decoder can decode all of it
    /// (a sync flush). Compression continues with the same window.
    pub fn flush(&mut self, output: &mut Vec<u8>) {
        match &mut self.engine {
            Engine::Fast(fast) => fast.flush(&mut self.writer, output),
            Engine::Chain(chain) => chain.flush(&mut self.writer, output),
            Engine::Stored(pending) => {
                if !pending.is_empty() {
                    write_stored(&mut self.writer, output, pending, false);
                    pending.clear();
                }
                write_stored(&mut self.writer, output, &[], false);
            }
        }
    }

    /// Emits the rest of the input as the final block and ends the stream
    /// on a byte boundary.
    pub fn finish(mut self, output: &mut Vec<u8>) {
        self.end(output);
    }

    /// [`Deflater::finish`] for an encoder that is used again: until then it
    /// takes no more input.
    pub(crate) fn end(&mut self, output: &mut Vec<u8>) {
        match &mut self.engine {
            Engine::Fast(fast) => fast.finish(&mut self.writer, output),
            Engine::Chain(chain) => chain.finish(&mut self.writer, output),
            Engine::Stored(pending) => {
                write_stored(&mut self.writer, output, pending, true);
                self.writer.align(output);
            }
        }
    }

    /// The number of input bytes written so far.
    #[must_use]
    pub const fn total_in(&self) -> u64 {
        self.total_in
    }
}

/// Level 0: emits a stored block for every [`MAX_STORED`] bytes once more
/// input follows them, so that the last block can carry BFINAL.
fn write_level0(pending: &mut Vec<u8>, mut input: &[u8], w: &mut BitWriter, out: &mut Vec<u8>) {
    while !input.is_empty() {
        if pending.len() == MAX_STORED {
            write_stored(w, out, pending, false);
            pending.clear();
        }
        if pending.is_empty() && input.len() > MAX_STORED {
            let (block, rest) = input.split_at(MAX_STORED);
            write_stored(w, out, block, false);
            input = rest;
            continue;
        }
        let take = (MAX_STORED - pending.len()).min(input.len());
        let (now, rest) = input.split_at(take);
        pending.extend_from_slice(now);
        input = rest;
    }
}

/// Compresses `input` into a raw DEFLATE stream in one call.
///
/// The result is the same as one [`Deflater::write`] of `input` followed
/// by [`Deflater::finish`].
#[must_use]
pub fn deflate(input: &[u8], level: Level) -> Vec<u8> {
    let mut output = Vec::with_capacity(output_estimate(input.len(), level));
    // Only this entry point knows the input cannot grow or be
    // preceded by a dictionary. Every link index fits the smaller
    // table, so every lookup agrees with the streaming parser.
    if input.len() <= chain::SHORT_INPUT && level.get() >= 2 {
        let mut stream = Stream::new(chain::ShortChain::new(level.config()));
        let mut writer = BitWriter::new();
        stream.write(input, &mut writer, &mut output);
        stream.finish(&mut writer, &mut output);
        return output;
    }
    let mut deflater = Deflater::new(level);
    deflater.write(input, &mut output);
    deflater.finish(&mut output);
    output
}

/// Compresses `input` into a raw DEFLATE stream in one call on up to
/// `threads` threads, one of which is the calling one.
///
/// The result is the same as that of [`deflate`]. Each thread compresses
/// one [segment](Deflater#segments) after the other, so an input of up to
/// [`Deflater::SEGMENT_LEN`] bytes uses one thread, and a longer one at
/// most a thread per segment. Level 0 uses one thread.
///
/// ```
/// use std::thread::available_parallelism;
/// use titanium_press::deflate::{Level, deflate, deflate_parallel};
///
/// let input = b"hello, hello ".repeat(200_000);
/// let threads = available_parallelism()?;
/// let output = deflate_parallel(&input, Level::DEFAULT, threads);
/// assert!(output == deflate(&input, Level::DEFAULT));
/// # Ok::<(), std::io::Error>(())
/// ```
#[cfg(feature = "std")]
#[must_use]
pub fn deflate_parallel(input: &[u8], level: Level, threads: NonZeroUsize) -> Vec<u8> {
    if !parallel::splits(input.len(), level, threads) {
        return deflate(input, level);
    }
    let (mut output, ()) = parallel::compress(&[], input, level, threads, 0);
    output.shrink_to_fit();
    output
}

/// A first output capacity: the exact size at level 0, else a guess.
fn output_estimate(len: usize, level: Level) -> usize {
    if level == Level::NONE {
        len + 5 * len.div_ceil(MAX_STORED).max(1)
    } else {
        len / 2 + 64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn levels() -> impl Iterator<Item = Level> {
        (0..=9).filter_map(Level::new)
    }

    /// Mixed test data: text, runs, a counter and noise.
    fn sample(len: usize) -> Vec<u8> {
        let mut state = 0x2545_f491_u32;
        let text = b"The quick brown fox jumps over the lazy dog. ";
        (0..len)
            .map(|i| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                match (i / 4096) % 4 {
                    0 => text[i % text.len()],
                    1 => 0,
                    2 => (i / 3) as u8,
                    _ => state as u8,
                }
            })
            .collect()
    }

    fn chunked(input: &[u8], level: Level, sizes: &[usize]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut deflater = Deflater::new(level);
        let mut rest = input;
        let mut i = 0;
        while !rest.is_empty() {
            let n = sizes[i % sizes.len()].min(rest.len());
            deflater.write(&rest[..n], &mut out);
            rest = &rest[n..];
            i += 1;
        }
        assert_eq!(deflater.total_in(), input.len() as u64);
        deflater.finish(&mut out);
        out
    }

    #[test]
    fn empty_input() {
        assert_eq!(deflate(b"", Level::NONE), [0x01, 0x00, 0x00, 0xff, 0xff]);
        for level in levels().skip(1) {
            assert_eq!(deflate(b"", level), [0x03, 0x00], "{level:?}");
        }
    }

    #[test]
    fn short_one_shot_uses_the_same_links_as_streaming() {
        let limit = chain::SHORT_INPUT;
        let mut data: Vec<u8> = (0..=limit).map(|i| (i % 5) as u8).collect();
        for (i, byte) in data[..limit / 2].iter_mut().enumerate() {
            *byte = (i.wrapping_mul(113) ^ (i >> 8)) as u8;
        }
        for n in [0, 1, 3, 4, 265, 266, limit - 1, limit, limit + 1] {
            for level in levels() {
                let input = &data[..n];
                assert_eq!(
                    deflate(input, level),
                    chunked(input, level, &[1, 255, 7, 4097]),
                    "{n} {level:?}"
                );
            }
        }
    }

    #[test]
    fn output_does_not_depend_on_input_splitting() {
        let input = sample(300_000);
        for level in levels() {
            let whole = deflate(&input, level);
            for sizes in [&[1usize][..], &[7, 1, 300], &[65535], &[4096, 65537]] {
                // Single bytes are slow: check a prefix with them.
                let input = if sizes == [1] {
                    &input[..70_000]
                } else {
                    &input
                };
                let expected = if sizes == [1] {
                    deflate(input, level)
                } else {
                    whole.clone()
                };
                assert_eq!(chunked(input, level, sizes), expected, "{level:?}");
            }
        }
    }

    #[test]
    fn level_zero_stores() {
        for len in [1usize, 65534, 65535, 65536, 131_070, 131_071, 200_000] {
            let input = sample(len);
            let out = deflate(&input, Level::NONE);
            let blocks = len.div_ceil(MAX_STORED);
            assert_eq!(out.len(), len + 5 * blocks, "{len}");
            assert_eq!(out.len(), output_estimate(len, Level::NONE));
            let mut at = 0;
            for i in 0..blocks {
                assert_eq!(out[at], u8::from(i + 1 == blocks), "{len}");
                let n = usize::from(u16::from_le_bytes([out[at + 1], out[at + 2]]));
                assert_eq!(&out[at + 5..at + 5 + n], &input[i * MAX_STORED..][..n]);
                at += 5 + n;
            }
            assert_eq!(chunked(&input, Level::NONE, &[1000, 70_000]), out);
        }
    }

    #[test]
    fn flush_ends_on_a_sync_marker() {
        for level in levels() {
            let mut out = Vec::new();
            let mut deflater = Deflater::new(level);
            deflater.write(b"abcabcabcabc", &mut out);
            deflater.flush(&mut out);
            assert_eq!(out[out.len() - 4..], [0x00, 0x00, 0xff, 0xff]);
            let flushed = out.len();
            deflater.flush(&mut out);
            assert_eq!(out.len(), flushed + 5, "{level:?}");
            deflater.write(b"abcabc", &mut out);
            deflater.finish(&mut out);
            assert!(out.len() > flushed + 5);
        }
    }

    #[test]
    fn compresses_repetitive_input() {
        let input = vec![b'x'; 1 << 20];
        // zlib 1.3 gives 4596 bytes at levels 1-3 and 1039 above.
        for level in levels().skip(1) {
            let out = deflate(&input, level);
            assert!(out.len() < 1400, "{level:?}: {}", out.len());
        }
        let text = sample(4096);
        let text: Vec<u8> = text.iter().copied().cycle().take(100_000).collect();
        let fast = deflate(&text, Level::FASTEST).len();
        let best = deflate(&text, Level::BEST).len();
        assert!(best <= fast && best < 2000, "{fast} {best}");
    }

    #[test]
    fn dictionary_changes_the_output() {
        let dictionary = b"a preset dictionary with some words in it";
        let input = b"some words in a preset dictionary";
        let plain = deflate(input, Level::DEFAULT);
        let mut primed = Vec::new();
        let deflater = Deflater::with_dictionary(Level::DEFAULT, dictionary);
        let mut deflater = deflater;
        deflater.write(input, &mut primed);
        deflater.finish(&mut primed);
        assert!(primed.len() < plain.len());
    }
}
