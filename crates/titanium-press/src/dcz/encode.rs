//! A single transport header followed by one or more Zstandard frames.

use alloc::vec::Vec;
use core::fmt;

use super::EncodeOptions;
use crate::Format;
use crate::checksum::Xxh64;
use crate::dictionary::{DictionaryError, PreparedDictionary};
use crate::zstd::DictionaryBlocks;

/// Hold encoded blocks of explicitly short frames until the length is
/// known, so that a decoder can schedule whole frames in parallel.
const HOLD: u64 = 8 << 20;

/// An incremental dcz encoder. The dictionary and its index are shared by
/// clones. The stream starts with one dictionary header and has one frame
/// unless a frame size is set.
///
/// The encoder buffers at most one block of input (up to 128 KiB).
/// Frames with a configured size up to 8 MiB also buffer compressed blocks
/// until the end of the frame or a flush. Those frames and frames that
/// fit in one block carry their content size unless flushed early.
///
/// The last byte of a full frame waits for the next frame, a flush or
/// the end of the stream. This keeps a reader from mistaking an
/// unfinished stream for a complete one.
#[derive(Clone)]
pub struct Encoder {
    dictionary: PreparedDictionary,
    blocks: DictionaryBlocks,
    limit: u64,
    checksum: Option<Xxh64>,
    /// Bytes of the current frame, including the pending block.
    frame_in: u64,
    total_in: u64,
    buffer: Vec<u8>,
    held: Vec<u8>,
    /// Whether the transport header and the current frame header have
    /// been written, respectively.
    announced: bool,
    started: bool,
    tail: Option<u8>,
}

impl fmt::Debug for Encoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encoder")
            .field("dictionary", &self.dictionary)
            .field("frame_in", &self.frame_in)
            .field("total_in", &self.total_in)
            .finish_non_exhaustive()
    }
}

impl Encoder {
    /// Starts a dcz stream, validating the dictionary and window before
    /// taking input.
    ///
    /// # Errors
    ///
    /// Returns a [`DictionaryError`] for a dictionary shorter than eight
    /// bytes or a window limit too small to encode.
    pub fn new(
        dictionary: PreparedDictionary,
        options: EncodeOptions,
    ) -> Result<Self, DictionaryError> {
        dictionary.validate(Format::Dcz)?;
        let window = options.window(dictionary.bytes().len())?;
        Ok(Self {
            dictionary,
            blocks: DictionaryBlocks::new(options.level, window, options.checksum),
            limit: DictionaryBlocks::frame_limit(options.frame_size),
            checksum: options.checksum.then(Xxh64::new),
            frame_in: 0,
            total_in: 0,
            buffer: Vec::new(),
            held: Vec::new(),
            announced: false,
            started: false,
            tail: None,
        })
    }

    /// Compresses `input`, appending completed bytes to `output`.
    pub fn write(&mut self, input: &[u8], output: &mut Vec<u8>) {
        self.write_checked(input, output, &|| false);
    }

    /// Emits enough for a decoder to recover all input so far. A partial
    /// frame remains open for more input.
    pub fn flush(&mut self, output: &mut Vec<u8>) {
        output.extend(self.tail.take());
        if !self.buffer.is_empty() {
            self.header(None, output, &|| false);
            self.block(false, output, &|| false);
        }
    }

    /// Completes the last frame. Empty input produces one empty frame.
    pub fn finish(mut self, output: &mut Vec<u8>) {
        self.finish_checked(output, &|| false);
    }

    /// The number of bytes accepted across all frames.
    #[must_use]
    pub const fn total_in(&self) -> u64 {
        self.total_in
    }

    #[cfg(feature = "tokio")]
    pub(crate) fn recycle(mut self) -> Vec<u8> {
        self.buffer.clear();
        self.buffer
    }

    #[cfg(feature = "tokio")]
    pub(crate) fn reuse(&mut self, mut buffer: Vec<u8>) {
        buffer.clear();
        self.buffer = buffer;
    }

    /// Cancellation consumes the query. Only the cleared input buffer can
    /// survive it in the pool.
    pub(crate) fn write_checked(
        &mut self,
        mut input: &[u8],
        output: &mut Vec<u8>,
        cancel: &dyn Fn() -> bool,
    ) -> bool {
        while !input.is_empty() {
            if cancel() {
                return false;
            }
            // Keep a full block pending until its last-block bit is known.
            if self.buffer.len() == self.blocks.size() && !self.block(false, output, cancel) {
                return false;
            }
            let room = self.blocks.size() - self.buffer.len();
            let count = (room.min(input.len()) as u64).min(self.limit - self.frame_in);
            let (part, rest) = input.split_at(count as usize);
            self.buffer.extend_from_slice(part);
            if let Some(hash) = &mut self.checksum {
                hash.update(part);
            }
            self.frame_in += count;
            self.total_in = self.total_in.saturating_add(count);
            if self.frame_in == self.limit {
                if !self.end(output, cancel) {
                    return false;
                }
                self.tail = output.pop();
            }
            input = rest;
        }
        !cancel()
    }

    pub(crate) fn finish_checked(
        &mut self,
        output: &mut Vec<u8>,
        cancel: &dyn Fn() -> bool,
    ) -> bool {
        if cancel() {
            return false;
        }
        output.extend(self.tail.take());
        if self.frame_in > 0 || self.total_in == 0 {
            return self.end(output, cancel);
        }
        !cancel()
    }

    fn end(&mut self, output: &mut Vec<u8>, cancel: &dyn Fn() -> bool) -> bool {
        if !self.block(true, output, cancel) {
            return false;
        }
        if let Some(hash) = &mut self.checksum {
            output.extend_from_slice(&(hash.value() as u32).to_le_bytes());
            *hash = Xxh64::new();
        }
        self.frame_in = 0;
        self.started = false;
        !cancel()
    }

    fn block(&mut self, last: bool, output: &mut Vec<u8>, cancel: &dyn Fn() -> bool) -> bool {
        if (last || self.limit > HOLD)
            && !self.header(last.then_some(self.frame_in), output, cancel)
        {
            return false;
        }
        let target = if self.started { output } else { &mut self.held };
        let position = self.frame_in - self.buffer.len() as u64;
        if !self.blocks.write(
            &self.buffer,
            position,
            &self.dictionary,
            last,
            target,
            cancel,
        ) {
            return false;
        }
        self.buffer.clear();
        true
    }

    fn header(
        &mut self,
        size: Option<u64>,
        output: &mut Vec<u8>,
        cancel: &dyn Fn() -> bool,
    ) -> bool {
        if self.started {
            return true;
        }
        if !self.announced {
            self.dictionary.write_header(Format::Dcz, output);
            self.announced = true;
        }
        output.extend(self.tail.take());
        self.blocks.header(size, output);
        for chunk in self.held.chunks(128 << 10) {
            if cancel() {
                return false;
            }
            output.extend_from_slice(chunk);
        }
        self.held.clear();
        self.started = true;
        true
    }
}

/// Each job takes one block or a group of short frames. A frame's last job
/// also computes its checksum, which needs the whole frame in order.
#[cfg(feature = "std")]
pub(super) fn parallel(
    input: &[u8],
    dictionary: &PreparedDictionary,
    options: EncodeOptions,
    threads: core::num::NonZeroUsize,
) -> Result<Vec<u8>, DictionaryError> {
    use crate::deflate::parallel::{Piece, join_jobs};

    let room = options.output_bound(input.len(), dictionary)?;
    let mut encoder = Encoder::new(dictionary.clone(), options)?;
    let block = encoder.blocks.size();
    let limit = usize::try_from(encoder.limit).unwrap_or(usize::MAX);
    let per_frame = limit.div_ceil(block);
    let count = input.len() / limit * per_frame + (input.len() % limit).div_ceil(block);
    let group = (block / limit).max(1);
    let jobs = count.div_ceil(group);
    if threads.get() == 1 || jobs <= 1 {
        let mut output = crate::dictionary::encoded_buffer(room, 0)?;
        encoder.write(input, &mut output);
        encoder.finish(&mut output);
        return Ok(output);
    }
    let mut output = crate::dictionary::encoded_buffer(room, room)?;
    output.resize(room, 0);
    let (mut output, ()) = join_jobs(output, 0, threads.get(), jobs, |state, job, mut bytes| {
        let blocks = state.get_or_insert_with(|| encoder.blocks.clone());
        if job == 0 {
            dictionary.write_header(Format::Dcz, &mut bytes);
        }
        let first = job * group;
        for part in first..count.min(first + group) {
            let base = part / per_frame * limit;
            let frame = &input[base..input.len().min(base.saturating_add(limit))];
            let start = part % per_frame * block;
            let end = frame.len().min(start + block);
            if start == 0 {
                let known = encoder.limit <= HOLD || frame.len() <= block;
                blocks.header(known.then_some(frame.len() as u64), &mut bytes);
            }
            let last = end == frame.len();
            blocks.write(
                &frame[start..end],
                start as u64,
                dictionary,
                last,
                &mut bytes,
                &|| false,
            );
            if last && options.checksum {
                bytes.extend_from_slice(&(Xxh64::checksum(frame) as u32).to_le_bytes());
            }
        }
        Piece {
            bytes,
            check: (),
            len: 0,
        }
    });
    output.shrink_to_fit();
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dcz::{Level, compress_with, decompress};
    use core::cell::Cell;
    use core::num::NonZeroU64;

    fn resource() -> PreparedDictionary {
        let mut x = 13u32;
        let mut bytes = Vec::new();
        for _ in 0..1024 {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            bytes.extend_from_slice(&x.to_be_bytes());
            bytes.extend_from_slice(b"and a bit more");
        }
        PreparedDictionary::new(&bytes).unwrap()
    }

    #[test]
    fn tiny_frame_output_bound() {
        let options = EncodeOptions {
            frame_size: NonZeroU64::new(1),
            ..EncodeOptions::default()
        };
        let dictionary = resource();
        assert_eq!(
            crate::dictionary::encoded_buffer(usize::MAX, 0),
            Err(DictionaryError::Capacity)
        );
        let size = options.output_bound(96 << 20, &dictionary);
        if usize::BITS == 32 {
            assert_eq!(size, Err(DictionaryError::Capacity));
        } else {
            assert_eq!(size, Ok(2_214_592_552));
        }
        assert_eq!(
            options.output_bound(isize::MAX as usize, &dictionary),
            Err(DictionaryError::Capacity)
        );
    }

    #[test]
    fn unflushed_pieces_give_identical_bytes() {
        let dict = resource();
        let input = dict.bytes().repeat(17);
        for size in [0, 1024, 160_001, 9 << 20] {
            let options = EncodeOptions {
                frame_size: NonZeroU64::new(size),
                ..EncodeOptions::default()
            };
            let mut encoder = Encoder::new(dict.clone(), options).unwrap();
            let mut encoded = Vec::new();
            for chunk in input.chunks(347) {
                encoder.write(chunk, &mut encoded);
            }
            assert_eq!(encoder.total_in(), input.len() as u64);
            encoder.finish(&mut encoded);
            assert!(compress_with(&input, &dict, &options).unwrap() == encoded);
            assert!(decompress(&encoded, dict.bytes()).unwrap() == input);
        }
    }

    #[test]
    fn flushes_and_frame_ends() {
        let dict = resource();
        let input = dict.bytes().repeat(9);
        let options = EncodeOptions {
            frame_size: NonZeroU64::new(150_000),
            checksum: false,
            max_window: Some(4096),
            ..EncodeOptions::default()
        };
        let mut encoder = Encoder::new(dict.clone(), options).unwrap();
        let mut output = Vec::new();
        let mut start = 0;
        for end in [0, 4070, 4096, 149_987, 150_000, input.len()] {
            encoder.write(&input[start..end], &mut output);
            encoder.flush(&mut output);
            let mut copy = output.clone();
            encoder.clone().finish(&mut copy);
            let prefix = decompress(&copy, dict.bytes()).unwrap();
            assert!(prefix == input[..end]);
            start = end;
        }
    }

    #[test]
    fn cancellation_during_parsing_and_finalization() {
        let dict = resource();
        let options = EncodeOptions {
            level: Level::BEST,
            ..EncodeOptions::default()
        };
        let mut encoder = Encoder::new(dict.clone(), options).unwrap();
        let mut output = Vec::new();
        encoder.write(dict.bytes(), &mut output);
        assert!(!encoder.clone().finish_checked(&mut output, &|| true));
        assert!(output.is_empty());
        let calls = Cell::new(0);
        let cancel = || {
            calls.set(calls.get() + 1);
            calls.get() == 5
        };
        assert!(!encoder.finish_checked(&mut output, &cancel));
        assert_eq!(calls.get(), 5);
        assert!(!output.is_empty() && output.len() < 55);
    }

    #[cfg(feature = "std")]
    #[test]
    fn parallel_blocks_and_frames() {
        use core::num::NonZeroUsize;

        let dict = resource();
        let mut input = dict.bytes().repeat(15);
        for byte in input.iter_mut().step_by(93) {
            *byte ^= 17;
        }
        let threads = NonZeroUsize::new(3).unwrap();
        for (level, size, window) in [
            (-9, 101, 1 << 20),
            (3, 0, 1 << 20),
            (8, 141_000, 1 << 20),
            (13, 32_000, 1 << 20),
            (14, 0, 1024),
            (22, 0, 1 << 20),
        ] {
            let options = EncodeOptions {
                level: Level::new(level).unwrap(),
                frame_size: NonZeroU64::new(size),
                max_window: Some(window),
                checksum: level % 2 == 0,
            };
            let one = compress_with(&input, &dict, &options).unwrap();
            let many = parallel(&input, &dict, options, threads).unwrap();
            assert!(one == many, "{level}");
            assert!(decompress(&many, dict.bytes()).unwrap() == input, "{level}");
        }
    }
}
