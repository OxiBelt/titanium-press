//! The input side that the parsers share: the window, the block in
//! progress and the positions between them.
//!
//! The window is a [`Ring`] of the last 64 KiB of the input. It keeps
//! the input of the block in progress, from which the block's literals
//! are written, and the 32 KiB before the parse position. A block ends
//! less than [`MAX_MATCH`] bytes after [`BLOCK_BYTES`] of input at the
//! latest.
//!
//! The parse advances only while the lookahead of the parser follows the
//! parse position, except when flushing or finishing, and blocks end at
//! positions that depend only on the data, so the output does not depend
//! on how the input was split into calls.
//!
//! After every [`SEGMENT_LEN`] bytes of input the stream flushes and starts
//! over, with the last 32 KiB as its dictionary. A segment depends on
//! nothing else before it, so streams that each compress some of the
//! segments write what a single stream writes.

use alloc::vec::Vec;

use super::block::{Block, MatchCosts};
use super::ring::{RING_SIZE, Ring};
use super::writer::BitWriter;

/// The DEFLATE window size, and the farthest match distance.
pub(super) const WSIZE: usize = 1 << 15;
/// The longest match.
pub(super) const MAX_MATCH: usize = 258;
/// The most matches of a block.
pub(super) const BLOCK_SEQS: usize = 1 << 14;
/// No match starts this far into a block, and the block ends where the
/// last match before it does, or a few literals later: a block has less
/// than [`MAX_MATCH`] bytes more.
pub(super) const BLOCK_BYTES: usize = 48 << 10;
/// The input of a segment. Shorter segments would cost more: each one
/// predicts its first block anew, cuts its last block short and enters
/// the 32 KiB before it into the tables again. Longer ones would leave
/// fewer to compress at the same time.
pub(super) const SEGMENT_LEN: usize = 1 << 20;
/// Stream offsets are reduced by this, a multiple of the ring size, once
/// they are a ring size above it, so that none wraps around.
const OFFSET_LIMIT: usize = 1 << 30;

const _: () = assert!(OFFSET_LIMIT.is_multiple_of(RING_SIZE));
// A whole window comes before every segment but the first.
const _: () = assert!(SEGMENT_LEN >= WSIZE);

/// The window and the block in progress.
#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq))]
pub(super) struct Window {
    pub(super) ring: Ring,
    /// The stream offset of the end of the input in the ring.
    pub(super) end: usize,
    /// The stream offset of the parse position.
    pub(super) pos: usize,
    /// The matches of the current block; its literals stay in the ring.
    pub(super) block: Block,
    /// The stream offset of the start of the current block.
    pub(super) block_start: usize,
    /// The stream offset of the literals after the last match.
    pub(super) run_start: usize,
}

/// A parser of the input in a [`Window`].
pub(super) trait Parser {
    /// The input that must follow the parse position, unless flushing.
    const LOOKAHEAD: usize;
    /// The window keeps the bytes this far before the parse position.
    const BACK: usize;

    /// Makes the parser as new.
    fn reset(&mut self);

    /// Enters the first `len` bytes of `ring`, a preset dictionary,
    /// into the tables of a new parser.
    fn prime(&mut self, ring: &Ring, len: usize);

    /// Parses from the parse position until it is past `stop` or the
    /// block is full, and returns whether the block is full: then no
    /// match is pending before the parse position. With `TAIL`, fewer
    /// than [`Parser::LOOKAHEAD`] bytes may follow a position, and the
    /// parse position moves unless the block is full.
    fn run<const TAIL: bool>(&mut self, window: &mut Window, stop: usize) -> bool;

    /// Takes note of the block that is about to be written, for the
    /// parse of the next one: the counts of its literals, and the `len`
    /// bytes of its input from the stream offset `start` in `ring`.
    fn block_parsed(&mut self, _literals: &[u32; 256], _ring: &Ring, _start: usize, _len: usize) {}

    /// Takes note of what the short matches of the block just written
    /// cost, if it had enough matches to tell.
    fn block_written(&mut self, _costs: Option<MatchCosts>) {}
}

/// A parser and its input: the state of a [`Deflater`](super::Deflater)
/// of the levels 1 to 9.
#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq))]
pub(super) struct Stream<P> {
    window: Window,
    parser: P,
    /// The input that the current segment still takes.
    segment_left: usize,
}

impl<P> core::fmt::Debug for Stream<P> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Stream")
            .field("pos", &self.window.pos)
            .field("end", &self.window.end)
            .finish_non_exhaustive()
    }
}

impl<P: Parser> Stream<P> {
    // The ring holds a block, the match that reaches past it, the input
    // that follows the parse position when the parse stops, and then
    // some room for more input.
    const FITS: () = assert!(
        BLOCK_BYTES + MAX_MATCH + P::LOOKAHEAD < RING_SIZE && P::BACK + P::LOOKAHEAD < RING_SIZE
    );

    pub(super) fn new(parser: P) -> Self {
        let () = Self::FITS;
        Self {
            window: Window {
                ring: Ring::new(),
                end: 0,
                pos: 0,
                block: Block::with_matches(0),
                block_start: 0,
                run_start: 0,
            },
            parser,
            segment_left: SEGMENT_LEN,
        }
    }

    #[cfg(test)]
    pub(super) fn parser_mut(&mut self) -> &mut P {
        &mut self.parser
    }

    /// Primes the window with the end of `dictionary`, before any input.
    pub(super) fn set_dictionary(&mut self, dictionary: &[u8]) {
        debug_assert!(self.window.end == 0);
        let start = dictionary.len().saturating_sub(WSIZE);
        let dictionary = &dictionary[start..];
        self.window.ring.write(0, dictionary);
        self.start(dictionary.len());
    }

    /// Starts a segment after the dictionary, the first `len` bytes of an
    /// otherwise empty ring, with a new parser.
    fn start(&mut self, len: usize) {
        let window = &mut self.window;
        window.end = len;
        window.pos = len;
        window.block_start = len;
        window.run_start = len;
        self.parser.prime(&window.ring, len);
        self.segment_left = SEGMENT_LEN;
    }

    /// Flushes and starts the next segment. This leaves the very state
    /// that [`Stream::set_dictionary`] gives a new stream for the last
    /// 32 KiB of the input, including the parts of the ring and of the
    /// tables that hold nothing, so both write the same from here on.
    fn restart(&mut self, w: &mut BitWriter, out: &mut Vec<u8>) {
        self.flush(w, out);
        self.window.ring.keep_last(self.window.end, WSIZE);
        self.parser.reset();
        self.start(WSIZE);
    }

    /// Parses `input`, emitting every block that fills up.
    pub(super) fn write(&mut self, mut input: &[u8], w: &mut BitWriter, out: &mut Vec<u8>) {
        // A match consumes at least three bytes. Size the initial
        // reservation from this write. Smaller writes can grow the
        // vector geometrically up to the same block limit.
        if self.window.end == self.window.block_start && !input.is_empty() {
            let bound = (input.len() / 3).min(BLOCK_SEQS);
            self.window.block.reserve_matches(bound.next_power_of_two());
        }
        while !input.is_empty() {
            // Wait for more input: the last segment ends with the stream.
            if self.segment_left == 0 {
                self.restart(w, out);
            }
            let window = &mut self.window;
            // The ring keeps the block in progress and the window before
            // the parse position; the parse left room after them.
            let keep = window.block_start.min(window.pos.saturating_sub(P::BACK));
            let room = (keep + RING_SIZE).saturating_sub(window.end);
            debug_assert!(room > 0);
            let take = room.min(self.segment_left).min(input.len());
            let (now, later) = input.split_at(take);
            window.ring.write(window.end, now);
            window.end += take;
            self.segment_left -= take;
            input = later;
            self.parse(w, out, false);
            let window = &mut self.window;
            // Every offset stays above the ring size: the window before
            // the parse position does not start below 0, as it does at
            // the start of the stream.
            if window.block_start >= OFFSET_LIMIT + RING_SIZE {
                window.end -= OFFSET_LIMIT;
                window.pos -= OFFSET_LIMIT;
                window.block_start -= OFFSET_LIMIT;
                window.run_start -= OFFSET_LIMIT;
            }
        }
    }

    /// Parses the rest of the input and emits the current block, if any,
    /// then an empty stored block, which ends byte-aligned.
    pub(super) fn flush(&mut self, w: &mut BitWriter, out: &mut Vec<u8>) {
        self.parse(w, out, true);
        if self.window.block_start < self.window.pos {
            self.emit_block(false, w, out);
        }
        super::block::write_stored(w, out, &[], false);
    }

    /// Parses the rest of the input and emits the final block.
    pub(super) fn finish(&mut self, w: &mut BitWriter, out: &mut Vec<u8>) {
        self.parse(w, out, true);
        self.emit_block(true, w, out);
        w.align(out);
    }

    /// Emits the current block, which covers the input up to the parse
    /// position.
    fn emit_block(&mut self, last: bool, w: &mut BitWriter, out: &mut Vec<u8>) {
        let window = &mut self.window;
        let len = window.pos - window.block_start;
        debug_assert!(len < BLOCK_BYTES + MAX_MATCH);
        if !last {
            self.parser.block_parsed(
                window.block.literal_counts(),
                &window.ring,
                window.block_start,
                len,
            );
        }
        let costs = window
            .block
            .emit(w, out, &window.ring, window.block_start, len, last);
        if !last {
            self.parser.block_written(costs);
        }
        window.block_start = window.pos;
        window.run_start = window.pos;
    }

    /// Parses while enough lookahead remains, or to the end of the input
    /// when `flush` is set.
    fn parse(&mut self, w: &mut BitWriter, out: &mut Vec<u8>, flush: bool) {
        // With the lookahead, nothing needs a check against the end.
        while self.window.pos + P::LOOKAHEAD <= self.window.end {
            let stop = self.window.end - P::LOOKAHEAD;
            if self.parser.run::<false>(&mut self.window, stop) {
                self.emit_block(false, w, out);
            }
        }
        if flush {
            while self.window.pos < self.window.end {
                let stop = self.window.end - 1;
                if self.parser.run::<true>(&mut self.window, stop) {
                    self.emit_block(false, w, out);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::chain::Chain;
    use super::super::fast::Fast;
    use super::super::level::Level;
    use super::*;

    /// A stream per level from 1 to 9, behind one type.
    #[derive(Clone, PartialEq)]
    enum Any {
        Fast(Stream<Fast>),
        Chain(Stream<Chain>),
    }

    impl Any {
        fn new(level: u8) -> Self {
            let config = Level::new(level).map(Level::config);
            match config {
                Some(config) if level >= 2 => Self::Chain(Stream::new(Chain::new(config))),
                _ => Self::Fast(Stream::new(Fast::new())),
            }
        }

        fn window(&mut self) -> &mut Window {
            match self {
                Self::Fast(stream) => &mut stream.window,
                Self::Chain(stream) => &mut stream.window,
            }
        }

        fn write(&mut self, input: &[u8], w: &mut BitWriter, out: &mut Vec<u8>) {
            match self {
                Self::Fast(stream) => stream.write(input, w, out),
                Self::Chain(stream) => stream.write(input, w, out),
            }
        }

        fn flush(&mut self, w: &mut BitWriter, out: &mut Vec<u8>) {
            match self {
                Self::Fast(stream) => stream.flush(w, out),
                Self::Chain(stream) => stream.flush(w, out),
            }
        }

        fn restart(&mut self, w: &mut BitWriter, out: &mut Vec<u8>) {
            match self {
                Self::Fast(stream) => stream.restart(w, out),
                Self::Chain(stream) => stream.restart(w, out),
            }
        }

        fn finish(&mut self, w: &mut BitWriter, out: &mut Vec<u8>) {
            match self {
                Self::Fast(stream) => stream.finish(w, out),
                Self::Chain(stream) => stream.finish(w, out),
            }
        }

        fn set_dictionary(&mut self, dictionary: &[u8]) {
            match self {
                Self::Fast(stream) => stream.set_dictionary(dictionary),
                Self::Chain(stream) => stream.set_dictionary(dictionary),
            }
        }

        /// Compresses `input` in pieces of `piece` bytes.
        fn compress(mut self, input: &[u8], piece: usize) -> Vec<u8> {
            let mut w = BitWriter::new();
            let mut out = Vec::new();
            for piece in input.chunks(piece.max(1)) {
                self.write(piece, &mut w, &mut out);
            }
            self.finish(&mut w, &mut out);
            out
        }
    }

    fn inflate(stream: &[u8]) -> Option<Vec<u8>> {
        let options = crate::deflate::InflateOptions::default();
        crate::deflate::inflate(stream, &options).ok()
    }

    /// Words, runs and noise.
    fn sample(len: usize, seed: u32) -> Vec<u8> {
        let mut state = seed | 1;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        let words = [
            &b"window"[..],
            b"ring",
            b"chain",
            b"a",
            b"of the",
            b"position",
        ];
        let mut out = Vec::with_capacity(len + 16);
        while out.len() < len {
            match next() % 16 {
                0 => out.extend(std::iter::repeat_n(b'-', next() as usize % 300)),
                1 | 2 => out.extend((0..next() % 9).map(|_| next() as u8)),
                _ => {
                    out.extend_from_slice(words[next() as usize % words.len()]);
                    out.push(b' ');
                }
            }
        }
        out.truncate(len);
        out
    }

    #[test]
    fn short_inputs_round_trip() {
        // The lengths around the hashed bytes, the shortest matches and
        // the lookahead; the repeats end in matches of every length.
        let lengths = (0..40).chain(255..275).chain([515, 530, 1000]);
        for len in lengths {
            let text = sample(len, 77);
            let repeats: Vec<u8> = b"abcde".iter().copied().cycle().take(len).collect();
            for level in 1..=9 {
                for input in [&text, &repeats] {
                    let out = Any::new(level).compress(input, len);
                    assert_eq!(inflate(&out).as_ref(), Some(input), "{level} {len}");
                }
            }
        }
    }

    #[test]
    fn long_inputs_round_trip_in_any_pieces() {
        // Several times the ring, in pieces up to more than the ring.
        let input = sample(400_000, 5);
        for level in 1..=9 {
            let whole = Any::new(level).compress(&input, input.len());
            assert_eq!(inflate(&whole).as_ref(), Some(&input), "{level}");
            assert!(whole.len() < input.len() / 2, "{level}");
            for piece in [261, 262, 263, 4097, 65_536, 100_000] {
                let out = Any::new(level).compress(&input, piece);
                assert!(out == whole, "{level} {piece}");
            }
        }
    }

    #[test]
    fn the_state_does_not_depend_on_the_size_of_the_writes() {
        // Enough input for several sweeps of the chains. A difference in
        // the tables may take much more to reach the output.
        let input = sample(150_000, 6);
        for level in 1..=9 {
            let mut whole = Any::new(level);
            let (mut w, mut out) = (BitWriter::new(), Vec::new());
            whole.write(&input, &mut w, &mut out);
            for size in [1000, 4096, 40_000] {
                let mut stream = Any::new(level);
                let (mut v, mut sink) = (BitWriter::new(), Vec::new());
                for piece in input.chunks(size) {
                    stream.write(piece, &mut v, &mut sink);
                }
                assert!(stream == whole, "{level} {size}");
                assert!(v == w && sink == out, "{level} {size}");
            }
        }
    }

    #[test]
    fn matches_reach_the_whole_window_and_no_farther() {
        let mut state = 0x1234_5678_u32;
        let mut noise = |n: usize| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (state >> 24) as u8
                })
                .collect()
        };
        let repeated = noise(300);
        for distance in [32_767, 32_768, 32_769, 65_535, 65_536, 65_537] {
            let mut input = repeated.clone();
            input.extend(noise(distance - 300));
            input.extend_from_slice(&repeated);
            input.extend(noise(100));
            for level in 1..=9 {
                let out = Any::new(level).compress(&input, 10_000);
                assert_eq!(inflate(&out).as_ref(), Some(&input), "{level} {distance}");
                // The chains find the repeat when it is in the window.
                let found = out.len() < input.len() - 200;
                if level >= 2 {
                    assert_eq!(found, distance <= WSIZE, "{level} {distance}");
                }
            }
        }
    }

    #[test]
    fn stream_offsets_wrap_without_a_trace() {
        // A stream that starts just below the offset limit reduces its
        // offsets soon, and compresses like one that starts at 0.
        let input = sample(500_000, 9);
        for level in [1, 2, 6, 9] {
            let mut input = input.clone();
            if level == 9 {
                // Change keys on either side of a rebase during a deep
                // search. Fill the real history before the first change.
                for chunk in input.chunks_mut(RING_SIZE).skip(1).step_by(2) {
                    for byte in chunk {
                        *byte &= 3;
                    }
                }
            }
            let expected = Any::new(level).compress(&input, 50_000);
            for back in [1, 2, 3] {
                let mut stream = Any::new(level);
                let start = OFFSET_LIMIT - back * RING_SIZE;
                let window = stream.window();
                window.end = start;
                window.pos = start;
                window.block_start = start;
                window.run_start = start;
                let mut probe = stream.clone();
                let out = stream.compress(&input, 50_000);
                assert!(out == expected, "{level} {back}");
                // The offsets did come down.
                let (mut w, mut sink) = (BitWriter::new(), Vec::new());
                probe.write(&input, &mut w, &mut sink);
                assert!(probe.window().end < OFFSET_LIMIT, "{level} {back}");
            }
        }
    }

    #[test]
    fn a_restarted_stream_is_as_new_with_its_window_as_the_dictionary() {
        // Inputs that turn the ring once or twice, end anywhere in it and
        // leave the chains with either key.
        let text = sample(150_000, 13);
        let digits: Vec<u8> = sample(90_001, 14).iter().map(|b| b & 3).collect();
        for level in 1..=9 {
            let mut stream = Any::new(level);
            let (mut w, mut out) = (BitWriter::new(), Vec::new());
            for input in [&text, &digits, &text] {
                stream.write(input, &mut w, &mut out);
                stream.restart(&mut w, &mut out);
                let mut new = Any::new(level);
                new.set_dictionary(&input[input.len() - WSIZE..]);
                assert!(stream == new, "{level}");
                assert!(w == BitWriter::new(), "{level}");
            }
        }
    }

    #[test]
    fn dictionary_is_the_window_before_the_input() {
        let dictionary = sample(40_000, 3);
        for level in 1..=9 {
            for used in [0, 1, 3, 4, 5, 300, WSIZE, 40_000] {
                let dictionary = &dictionary[dictionary.len() - used..];
                let tail = &dictionary[used.saturating_sub(WSIZE)..];
                // The end of the dictionary again, which matches it.
                let input = if used >= 3000 {
                    dictionary[used - 3000..].to_vec()
                } else {
                    sample(3000, 4)
                };
                let mut stream = Any::new(level);
                stream.set_dictionary(dictionary);
                let out = stream.compress(&input, 1000);
                if used >= 3000 {
                    assert!(out.len() < 300, "{level} {used}: {}", out.len());
                }
                let mut inflater = crate::deflate::Inflater::new();
                inflater.preset_dictionary(tail);
                let mut decoded = vec![0; input.len() + 1];
                let progress = inflater.decompress(&out, &mut decoded);
                assert!(progress.is_ok() && inflater.is_done(), "{level} {used}");
                decoded.truncate(inflater.total_out() as usize);
                assert_eq!(decoded, input, "{level} {used}");
            }
        }
    }

    #[test]
    fn flushes_after_a_dictionary_round_trip_around_the_ring() {
        // A dictionary, then several times the ring in pieces that each
        // end in a flush: blocks of any length at any place in the ring.
        let dictionary = sample(70_000, 11);
        let input = sample(300_000, 12);
        for level in 1..=9 {
            for (used, piece) in [(1, 60_000), (300, 777), (WSIZE, 4099), (70_000, 65_537)] {
                let dictionary = &dictionary[..used];
                let mut stream = Any::new(level);
                stream.set_dictionary(dictionary);
                let (mut w, mut out) = (BitWriter::new(), Vec::new());
                for piece in input.chunks(piece) {
                    stream.write(piece, &mut w, &mut out);
                    stream.flush(&mut w, &mut out);
                }
                stream.finish(&mut w, &mut out);
                let mut inflater = crate::deflate::Inflater::new();
                inflater.preset_dictionary(&dictionary[used.saturating_sub(WSIZE)..]);
                let mut decoded = vec![0; input.len() + 1];
                let progress = inflater.decompress(&out, &mut decoded);
                assert!(progress.is_ok() && inflater.is_done(), "{level} {used}");
                decoded.truncate(inflater.total_out() as usize);
                assert!(decoded == input, "{level} {used}");
            }
        }
    }
}
