//! The xz encoder.

mod blocks;
mod chains;
mod container;
mod fast;
mod level;
#[cfg(any(feature = "std", test))]
mod maps;
mod matches;
mod model;
mod optimal;
#[cfg(feature = "std")]
mod parallel;
mod parse;
mod price;
mod range;
mod segment;
mod trees;

use alloc::vec::Vec;
#[cfg(feature = "std")]
use core::num::NonZeroUsize;
use core::num::{NonZeroU16, NonZeroU64};

pub use level::Level;

use super::Check;
use super::index::padding;
use container::{Digest, Records, block_header, dictionary, stream_header};
use level::Settings;
use segment::{Data, LOOKAHEAD, SEGMENT, Serial};

/// The largest block. Positions in a block fit into 31 bits.
const MAX_BLOCK: u32 = 1 << 31;

/// A block for which the options give no size ends after this many times
/// the dictionary size, and not before [`LEAST_BLOCK`] bytes. So the data
/// that the next one cannot refer to makes it up to 0.1% larger.
const DICTIONARIES: u32 = if cfg!(fuzzing) { 2 } else { 48 };
const LEAST_BLOCK: u32 = if cfg!(fuzzing) { 0 } else { 24 << 20 };

/// Options of the encoders.
///
/// ```
/// use titanium_press::xz::{Check, EncodeOptions, Level, compress_with};
///
/// let options = EncodeOptions {
///     level: Level::BEST,
///     check: Check::Sha256,
///     ..EncodeOptions::default()
/// };
/// assert!(!compress_with(b"hello", &options).is_empty());
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct EncodeOptions {
    /// How hard to compress.
    pub level: Level,
    /// The integrity check of the data.
    pub check: Check,
    /// The bytes of input in each block but the last, at most 2 GiB.
    ///
    /// Decoders can work on several blocks at the same time, but every block
    /// forgets the data before it. `None`, the default, makes blocks that
    /// are so long that this costs up to about 0.1% of space: 48 times the
    /// dictionary size, which is 384 MiB at the default level, but at least
    /// 24 MiB and at most 2 GiB. Blocks of three times the dictionary size,
    /// as `xz -T0` makes them, take 0.5% to 1.5% more space than a single
    /// one, and small ones much more. With a size, the header of each block
    /// says how long it is, so that `xz -d -T0` can use several threads as
    /// well.
    pub block_size: Option<NonZeroU64>,
    /// How much longer more blocks may make the output, in ten-thousandths:
    /// 10 for 0.1%.
    ///
    /// Several threads can decode a stream only if it has several blocks.
    /// With a budget, the encoder looks for the places where a new block
    /// costs the least, such as those between the files of an archive, and
    /// makes the longest block as short as the budget allows. No block gets
    /// longer than without one. The encoder only estimates what a block
    /// costs. Most outputs get longer by about half of the budget, but some
    /// by more than all of it: random words by up to four times as much, and
    /// data that comes again and again with a changed byte in every nine by
    /// up to twelve times.
    ///
    /// Inputs of several hundred MB often have enough such places. At the
    /// default level and with a budget of 10, 16 threads decode archives of
    /// that size three to seven times as fast as one, and with 50 six to
    /// twelve times. Shorter inputs gain less. Most of up to 50 MB stay in
    /// one block at this level, as a second one costs more than the budget.
    /// If there are several, the header of each says how long it is, as with
    /// a [`block_size`](Self::block_size).
    ///
    /// The encoder needs the whole input for this. So only [`compress_with`]
    /// and [`compress_parallel_with`] do it, unless the options have a size
    /// for the blocks as well. They first read the input once. On one thread
    /// that adds one or two percent to the time at the default level, about
    /// ten at the fastest ones, and more if there is little to encode.
    pub block_budget: Option<NonZeroU16>,
}

impl EncodeOptions {
    fn block_bytes(&self) -> u32 {
        match self.block_size {
            Some(size) => size.get().min(MAX_BLOCK.into()) as u32,
            None => {
                let dictionary = self.level.settings().dictionary;
                let size = dictionary.saturating_mul(DICTIONARIES);
                size.clamp(LEAST_BLOCK, MAX_BLOCK)
            }
        }
    }

    /// The blocks of `input` if the options have a budget for them, and if
    /// there are several.
    fn chosen_blocks<'a>(&self, input: &'a [u8], threads: usize) -> Option<Vec<&'a [u8]>> {
        let budget = self.block_budget?.get();
        if self.block_size.is_some() || input.len() <= SEGMENT {
            return None;
        }
        let window = self.level.settings().dictionary as usize;
        let longest = self.block_bytes() as usize;
        let blocks = blocks::choose(input, window, budget, longest, threads);
        (blocks.len() > 1).then_some(blocks)
    }

    /// The settings of a stream, where `whole` is the size of the longest
    /// block, or of an input that is small, if it is known: nothing is
    /// prepared for more data than that.
    fn settings(&self, whole: Option<usize>) -> (Settings, u8) {
        let mut settings = self.level.settings();
        let most = settings.dictionary.min(self.block_bytes());
        let most = whole.map_or(most, |whole| most.min(whole as u32));
        let (byte, size) = dictionary(most);
        settings.dictionary = size;
        (settings, byte)
    }
}

/// Writes the container around the chunks.
struct Writer {
    options: EncodeOptions,
    records: Records,
    /// The dictionary size byte.
    dictionary: u8,
    /// Whether the headers have the sizes of the blocks. Then the chunks
    /// wait in `packed` for the end of the block.
    sizes: bool,
    packed: Vec<u8>,
    digest: Digest,
    /// The length of the header of the current block, or 0 if it waits.
    header: usize,
    /// The compressed size of the current block so far.
    written: u64,
}

impl Writer {
    fn new(options: &EncodeOptions) -> Self {
        Self {
            options: *options,
            records: Records::default(),
            dictionary: 0,
            sizes: options.block_size.is_some(),
            packed: Vec::new(),
            digest: Digest::new(options.check),
            header: 0,
            written: 0,
        }
    }

    /// Starts a block.
    fn start_block(&mut self, out: &mut Vec<u8>) {
        self.digest = Digest::new(self.options.check);
        self.written = 0;
        if !self.sizes {
            self.header = block_header(self.dictionary, None, out);
        }
    }

    /// Appends the chunks that `write` makes of `data`.
    fn chunks(&mut self, data: &[u8], out: &mut Vec<u8>, write: impl FnOnce(&mut Vec<u8>)) {
        self.digest.update(data);
        if self.sizes {
            write(&mut self.packed);
        } else {
            let before = out.len();
            write(out);
            self.written += (out.len() - before) as u64;
        }
    }

    /// Ends a block of `size` bytes.
    fn end_block(&mut self, size: u32, out: &mut Vec<u8>) {
        let size = u64::from(size);
        if self.sizes {
            self.packed.push(0);
            self.written = self.packed.len() as u64;
            self.header = block_header(self.dictionary, Some((self.written, size)), out);
            out.append(&mut self.packed);
        } else {
            out.push(0);
            self.written += 1;
        }
        out.resize(out.len() + padding(self.written), 0);
        self.digest.write(out);
        let check = self.options.check;
        self.records.add(self.header, self.written, check, size);
    }

    /// Appends these blocks.
    fn blocks<'a>(
        &mut self,
        serial: &mut Serial,
        settings: Settings,
        blocks: impl IntoIterator<Item = &'a [u8]>,
        out: &mut Vec<u8>,
    ) {
        for block in blocks {
            serial.start_block(settings);
            self.start_block(out);
            let mut start = 0;
            while start < block.len() {
                let end = block.len().min(start + SEGMENT);
                let data = Data {
                    bytes: block,
                    base: 0,
                    last: true,
                };
                self.chunks(&block[start..end], out, |out| {
                    serial.segment(data, start as u32, end as u32, out);
                });
                start = end;
            }
            self.end_block(block.len() as u32, out);
        }
    }
}

/// Compresses `input` into an xz stream.
///
/// ```
/// use titanium_press::xz;
///
/// let input = b"hello, hello, hello";
/// let stream = xz::compress(input, xz::Level::DEFAULT);
/// let output = xz::decompress(&stream, &xz::DecodeOptions::default());
/// assert_eq!(output.unwrap(), input);
/// ```
#[must_use]
pub fn compress(input: &[u8], level: Level) -> Vec<u8> {
    let options = EncodeOptions {
        level,
        ..EncodeOptions::default()
    };
    compress_with(input, &options)
}

/// Compresses `input` into an xz stream with `options`.
#[must_use]
pub fn compress_with(input: &[u8], options: &EncodeOptions) -> Vec<u8> {
    let mut out = Vec::new();
    let mut writer = Writer::new(options);
    stream_header(options.check, &mut out);
    let chosen = options.chosen_blocks(input, 1);
    let whole = match &chosen {
        Some(blocks) => longest(blocks),
        None => (input.len() <= SEGMENT).then_some(input.len()),
    };
    let (settings, dictionary) = options.settings(whole);
    writer.dictionary = dictionary;
    writer.sizes |= chosen.is_some();
    let mut serial = Serial::new();
    match chosen {
        Some(blocks) => writer.blocks(&mut serial, settings, blocks, &mut out),
        None => {
            let blocks = input.chunks(options.block_bytes() as usize);
            writer.blocks(&mut serial, settings, blocks, &mut out);
        }
    }
    writer.records.finish(options.check, &mut out);
    out
}

/// The length of the longest of `blocks`.
fn longest(blocks: &[&[u8]]) -> Option<usize> {
    blocks.iter().map(|block| block.len()).max()
}

/// Compresses `input` into an xz stream in one call on up to `threads`
/// threads, one of which is the calling one.
///
/// The result is the same as that of [`compress`]: the number of threads
/// changes only the time and the memory. The threads share the search for
/// matches in the same data, so the stream need not be divided into blocks
/// for them. An input of up to 1 MiB uses one thread.
///
/// Each thread holds up to some 100 MB at the levels from 4 on, besides what
/// a [`Level`] needs. For the output, memory for the length of the input is
/// reserved, of which only the length of the output is used in the end.
///
/// ```
/// use std::thread::available_parallelism;
/// use titanium_press::xz::{Level, compress, compress_parallel};
///
/// let input = b"hello, hello ".repeat(100_000);
/// let threads = available_parallelism()?;
/// let output = compress_parallel(&input, Level::FASTEST, threads);
/// assert!(output == compress(&input, Level::FASTEST));
/// # Ok::<(), std::io::Error>(())
/// ```
#[cfg(feature = "std")]
#[must_use]
pub fn compress_parallel(input: &[u8], level: Level, threads: NonZeroUsize) -> Vec<u8> {
    let options = EncodeOptions {
        level,
        ..EncodeOptions::default()
    };
    compress_parallel_with(input, &options, threads)
}

/// [`compress_with`] on up to `threads` threads, as
/// [`compress_parallel`].
#[cfg(feature = "std")]
#[must_use]
pub fn compress_parallel_with(
    input: &[u8],
    options: &EncodeOptions,
    threads: NonZeroUsize,
) -> Vec<u8> {
    if threads.get() == 1 || input.len() <= SEGMENT {
        return compress_with(input, options);
    }
    parallel::compress(input, options, threads.get())
}

/// A streaming xz encoder.
///
/// It takes the input in pieces of any size; the output does not depend on
/// how the input is split. Without [`flush`](Self::flush), it is that of
/// [`compress_with`] for the whole input, but a
/// [`block_budget`](EncodeOptions::block_budget) changes nothing here.
///
/// The encoder holds back a little more than 1 MiB of input, and with a
/// [`block_size`](EncodeOptions::block_size) the output of a block until
/// its end.
///
/// ```
/// use titanium_press::xz::{Encoder, Level, compress};
///
/// let mut encoder = Encoder::new(Level::DEFAULT);
/// let mut stream = Vec::new();
/// encoder.write(b"hello, ", &mut stream);
/// encoder.write(b"world", &mut stream);
/// encoder.finish(&mut stream);
/// assert_eq!(stream, compress(b"hello, world", Level::DEFAULT));
/// ```
pub struct Encoder {
    options: EncodeOptions,
    writer: Writer,
    serial: Serial,
    /// Set with the first segment.
    settings: Option<Settings>,
    /// Whether the header of the stream is written.
    started: bool,
    /// The input that the encoder still needs, from `first` on: that within
    /// its reach before `start`, and what is not compressed yet.
    window: Vec<u8>,
    first: usize,
    /// The position of the first byte needed in the block.
    base: u32,
    /// The position of the next segment in the block, 0 if that starts a
    /// new block.
    start: u32,
    total_in: u64,
}

impl core::fmt::Debug for Encoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Encoder")
            .field("options", &self.options)
            .field("total_in", &self.total_in)
            .finish_non_exhaustive()
    }
}

impl Encoder {
    /// An encoder with the default [`Check`].
    #[must_use]
    pub fn new(level: Level) -> Self {
        Self::with_options(EncodeOptions {
            level,
            ..EncodeOptions::default()
        })
    }

    /// An encoder with `options`.
    #[must_use]
    pub fn with_options(options: EncodeOptions) -> Self {
        Self {
            options,
            writer: Writer::new(&options),
            serial: Serial::new(),
            settings: None,
            started: false,
            window: Vec::new(),
            first: 0,
            base: 0,
            start: 0,
            total_in: 0,
        }
    }

    /// The number of input bytes written so far.
    #[must_use]
    pub fn total_in(&self) -> u64 {
        self.total_in
    }

    /// Compresses `input`, appending the bytes completed so far to
    /// `output`.
    pub fn write(&mut self, mut input: &[u8], output: &mut Vec<u8>) {
        self.total_in += input.len() as u64;
        while !input.is_empty() {
            let more = (SEGMENT + LOOKAHEAD).saturating_sub(self.waiting());
            let (now, rest) = input.split_at(more.min(input.len()));
            self.window.extend_from_slice(now);
            input = rest;
            while self.waiting() >= SEGMENT + LOOKAHEAD {
                self.segment(false, output);
            }
        }
    }

    /// Appends what a decoder needs to decode all input so far. That makes
    /// the stream longer than without the call: by about 10 bytes at the
    /// levels 0 to 3, and by 15 to 200 for most data at the others, more the
    /// longer the last call is ago. Lists of hashes and the like can take
    /// some thousand bytes more there. With a
    /// [`block_size`](EncodeOptions::block_size), this ends the block.
    pub fn flush(&mut self, output: &mut Vec<u8>) {
        self.start_stream(output);
        while self.waiting() > 0 {
            self.segment(false, output);
        }
        if self.writer.sizes {
            self.end_block(output);
        }
    }

    /// Ends the stream, appending the rest of it to `output`.
    pub fn finish(mut self, output: &mut Vec<u8>) {
        self.start_stream(output);
        while self.waiting() > 0 {
            self.segment(true, output);
        }
        self.end_block(output);
        self.writer.records.finish(self.options.check, output);
    }

    fn start_stream(&mut self, output: &mut Vec<u8>) {
        if !self.started {
            self.started = true;
            stream_header(self.options.check, output);
        }
    }

    /// Where the next segment starts in the window.
    fn at(&self) -> usize {
        self.first + (self.start - self.base) as usize
    }

    /// The bytes that are not compressed yet.
    fn waiting(&self) -> usize {
        self.window.len() - self.at()
    }

    /// Compresses the next segment; `last` says that no more input follows.
    fn segment(&mut self, last: bool, output: &mut Vec<u8>) {
        self.start_stream(output);
        let waiting = self.waiting();
        let settings = *self.settings.get_or_insert_with(|| {
            let whole = (last && waiting <= SEGMENT).then_some(waiting);
            let (settings, dictionary) = self.options.settings(whole);
            self.writer.dictionary = dictionary;
            settings
        });
        if self.start == 0 {
            self.serial.start_block(settings);
            self.writer.start_block(output);
        }
        let block_left = (self.options.block_bytes() - self.start) as usize;
        let len = waiting.min(SEGMENT).min(block_left);
        let ends_block = len == block_left;
        let at = self.at();
        // The next block is not for the trees of this one.
        let known = self.window.len().min(at + block_left);
        let data = Data {
            bytes: &self.window[self.first..known],
            base: self.base,
            last: last || known == at + block_left,
        };
        let end = self.start + len as u32;
        let (serial, start) = (&mut self.serial, self.start);
        let bytes = &self.window[at..at + len];
        self.writer.chunks(bytes, output, |out| {
            serial.segment(data, start, end, out);
        });
        self.start = end;
        if ends_block {
            self.end_block(output);
        } else {
            self.slide(settings);
        }
    }

    /// Ends the block, if one has started.
    fn end_block(&mut self, output: &mut Vec<u8>) {
        if self.start != 0 {
            self.writer.end_block(self.start, output);
            self.first = self.at();
            (self.base, self.start) = (0, 0);
            self.shrink(4 * SEGMENT);
        }
    }

    /// Passes over what is out of reach.
    fn slide(&mut self, settings: Settings) {
        let reach = settings.reach();
        let gone = ((self.start - self.base) as usize).saturating_sub(reach) & !3;
        self.first += gone;
        self.base += gone as u32;
        self.shrink((reach / 2).max(4 * SEGMENT));
    }

    /// Drops the bytes that are not needed once there are more than
    /// `enough`, so that the others are not moved too often.
    fn shrink(&mut self, enough: usize) {
        if self.first > enough || self.first == self.window.len() {
            self.window.drain(..self.first);
            self.first = 0;
        }
    }
}
