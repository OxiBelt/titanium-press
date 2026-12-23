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
//! segments write what a single stream writes. The parse starts a little
//! before the segment: the end of the dictionary gives two blocks that are
//! not written, but predict the first block of the segment. Stream offsets
//! count from the start of the dictionary of the segment, so none is larger
//! than the sum of [`SEGMENT_LEN`] and 32 KiB.

use alloc::vec::Vec;
use core::ops::Range;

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
/// The input of a segment. Shorter segments would cost more: each one ends
/// with a sync marker, predicts its first block from the last few KiB before
/// it alone and enters the 32 KiB before it into the tables again. Longer
/// ones would leave fewer to compress at the same time.
pub(super) const SEGMENT_LEN: usize = 1 << 20;

/// After at most this much input, a stream is made as new by clearing only
/// what the input has left in the ring and the tables.
#[cfg(feature = "std")]
const SHORT_RESET: usize = 8 << 10;
#[cfg(feature = "std")]
const _: () = assert!(SHORT_RESET <= WSIZE);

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
    /// No match of the current block starts from this stream offset on.
    pub(super) block_end: usize,
    /// The stream offset of the literals after the last match.
    pub(super) run_start: usize,
}

impl Window {
    /// Starts a block of `len` bytes, and up to [`MAX_MATCH`] more, at the
    /// parse position.
    fn start_block(&mut self, len: usize) {
        self.block_start = self.pos;
        self.block_end = self.pos + len;
        self.run_start = self.pos;
    }
}

/// A parser of the input in a [`Window`].
pub(super) trait Parser {
    /// The input that must follow the parse position, unless flushing.
    const LOOKAHEAD: usize;
    /// The window keeps the bytes this far before the parse position.
    const BACK: usize;
    /// The bytes before a segment that are parsed as two blocks, which are
    /// not written, for the prediction of the next one: 0 if the parser
    /// predicts nothing.
    const DRY_RUN: usize = 0;
    /// [`BLOCK_BYTES`] of the first block after them.
    const FIRST_BLOCK: usize = BLOCK_BYTES;

    /// Makes the parser as new.
    fn reset(&mut self);

    /// The same for a parser that has seen only the first `len` bytes of
    /// `ring`, at most [`WSIZE`]: clears what they entered into the tables
    /// instead of all of the tables. With more input, a parser may also have
    /// moved entries that no byte in the ring leads to.
    #[cfg(feature = "std")]
    fn reset_short(&mut self, ring: &Ring, len: usize);

    /// Enters the first `len` bytes of `ring`, a preset dictionary,
    /// into the tables of a new parser.
    fn prime(&mut self, ring: &Ring, len: usize);

    /// The same for the first [`WSIZE`] bytes of `ring`, the input before a
    /// segment, except for the last [`Parser::DRY_RUN`] positions.
    fn prime_segment(&mut self, ring: &Ring) {
        self.prime(ring, WSIZE);
    }

    /// Whether the next blocks are the ones before a segment.
    fn set_dry(&mut self, _dry: bool) {}

    /// Parses from the parse position until it is past `stop` or the
    /// block is full, and returns whether the block is full: then no
    /// match is pending before the parse position. With `TAIL`, fewer
    /// than [`Parser::LOOKAHEAD`] bytes may follow a position, and the
    /// parse position moves unless the block is full.
    fn run<const TAIL: bool>(&mut self, window: &mut Window, stop: usize) -> bool;

    /// Takes note of the block that is about to be written, for the
    /// parse of the next one: the counts of its literals, and its input
    /// at the stream offsets `block` in `ring`.
    fn block_parsed(&mut self, _literals: &[u32; 256], _ring: &Ring, _block: Range<usize>) {}

    /// Takes note of what the short matches of the block just written
    /// cost, or would cost, if it had enough matches to tell.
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
    // The first block before a segment never reaches the end of the second,
    // and the first block of the segment is no longer than the others.
    const PREDICTS: () = assert!(
        (P::DRY_RUN == 0 || P::DRY_RUN / 2 > MAX_MATCH)
            && P::DRY_RUN <= WSIZE
            && P::FIRST_BLOCK <= BLOCK_BYTES
    );

    pub(super) fn new(parser: P) -> Self {
        let ((), ()) = (Self::FITS, Self::PREDICTS);
        Self {
            window: Window {
                ring: Ring::new(),
                end: 0,
                pos: 0,
                block: Block::with_matches(0),
                block_start: 0,
                block_end: BLOCK_BYTES,
                run_start: 0,
            },
            parser,
            segment_left: SEGMENT_LEN,
        }
    }

    #[cfg(any(test, feature = "tokio"))]
    pub(super) fn parser_mut(&mut self) -> &mut P {
        &mut self.parser
    }

    /// Primes the window with the end of `dictionary`, before any input.
    pub(super) fn set_dictionary(&mut self, dictionary: &[u8]) {
        debug_assert!(self.window.end == 0);
        let start = dictionary.len().saturating_sub(WSIZE);
        let dictionary = &dictionary[start..];
        self.window.ring.write(0, dictionary);
        self.window.end = dictionary.len();
        self.window.pos = dictionary.len();
        self.parser.prime(&self.window.ring, dictionary.len());
        self.window.start_block(BLOCK_BYTES);
    }

    /// Makes a new stream start a segment after the input `before`, or one
    /// with a dictionary if that is less than a window.
    pub(super) fn set_segment(&mut self, before: &[u8]) {
        if before.len() < WSIZE {
            self.set_dictionary(before);
            return;
        }
        debug_assert!(self.window.end == 0);
        let window = &before[before.len() - WSIZE..];
        self.window.ring.write(0, window);
        self.start_segment();
    }

    /// Starts over at any point. Only the allocations stay: the state is
    /// that of a new stream.
    #[cfg(feature = "std")]
    pub(super) fn reset(&mut self) {
        let window = &mut self.window;
        if window.end <= SHORT_RESET {
            self.parser.reset_short(&window.ring, window.end);
            window.ring.clear_first(window.end);
        } else {
            self.parser.reset();
            window.ring.keep_last(0, 0);
        }
        window.block.clear();
        (window.end, window.pos) = (0, 0);
        window.start_block(BLOCK_BYTES);
        self.segment_left = SEGMENT_LEN;
    }

    /// Flushes and starts the next segment. This leaves the very state
    /// that [`Stream::set_segment`] gives a new stream for the last 32 KiB
    /// of the input, including the parts of the ring and of the tables
    /// that hold nothing, so both write the same from here on.
    fn restart(&mut self, w: &mut BitWriter, out: &mut Vec<u8>) {
        self.flush(w, out);
        self.window.ring.keep_last(self.window.end, WSIZE);
        self.segment_left = SEGMENT_LEN;
        self.parser.reset();
        self.start_segment();
    }

    /// Starts a segment after the input before it, the first [`WSIZE`]
    /// bytes of an otherwise empty ring, with a new parser. The end of that
    /// input predicts the first block.
    fn start_segment(&mut self) {
        self.window.end = WSIZE;
        self.window.pos = WSIZE - P::DRY_RUN;
        self.parser.prime_segment(&self.window.ring);
        if P::DRY_RUN > 0 {
            self.parser.set_dry(true);
            for end in [WSIZE - P::DRY_RUN / 2, WSIZE] {
                self.window.start_block(end - self.window.pos);
                let is_full = self.fill_block(true);
                debug_assert!(is_full);
                self.note_block();
                let costs = self.window.block.discard();
                self.parser.block_written(costs);
            }
            self.parser.set_dry(false);
        }
        debug_assert!(self.window.pos == WSIZE);
        self.window.start_block(P::FIRST_BLOCK);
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
        if !last {
            self.note_block();
        }
        let window = &mut self.window;
        let start = window.block_start;
        let len = window.pos - start;
        debug_assert!(len < BLOCK_BYTES + MAX_MATCH);
        let costs = window.block.emit(w, out, &window.ring, start, len, last);
        if !last {
            self.parser.block_written(costs);
        }
        self.window.start_block(BLOCK_BYTES);
    }

    /// Tells the parser what the current block holds.
    fn note_block(&mut self) {
        let window = &mut self.window;
        let block = window.block_start..window.pos;
        let literals = window.block.literal_counts();
        self.parser.block_parsed(literals, &window.ring, block);
    }

    /// Parses while enough lookahead remains, or to the end of the input
    /// when `flush` is set, and emits every block that fills up.
    fn parse(&mut self, w: &mut BitWriter, out: &mut Vec<u8>, flush: bool) {
        while self.fill_block(flush) {
            self.emit_block(false, w, out);
        }
    }

    /// The same up to the end of the current block. Returns whether the
    /// block is full.
    fn fill_block(&mut self, flush: bool) -> bool {
        // With the lookahead, nothing needs a check against the end.
        while self.window.pos + P::LOOKAHEAD <= self.window.end {
            let stop = self.window.end - P::LOOKAHEAD;
            if self.parser.run::<false>(&mut self.window, stop) {
                return true;
            }
        }
        while flush && self.window.pos < self.window.end {
            let stop = self.window.end - 1;
            if self.parser.run::<true>(&mut self.window, stop) {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::super::chain::Chain;
    use super::super::fast::Fast;
    use super::super::level::Level;
    use super::*;

    const FIRST_BLOCK: usize = <Chain as Parser>::FIRST_BLOCK;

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

        #[cfg(feature = "std")]
        fn end(&self) -> usize {
            match self {
                Self::Fast(stream) => stream.window.end,
                Self::Chain(stream) => stream.window.end,
            }
        }

        fn set_dictionary(&mut self, dictionary: &[u8]) {
            match self {
                Self::Fast(stream) => stream.set_dictionary(dictionary),
                Self::Chain(stream) => stream.set_dictionary(dictionary),
            }
        }

        fn set_segment(&mut self, before: &[u8]) {
            match self {
                Self::Fast(stream) => stream.set_segment(before),
                Self::Chain(stream) => stream.set_segment(before),
            }
        }

        #[cfg(feature = "std")]
        fn reset(&mut self) {
            match self {
                Self::Fast(stream) => stream.reset(),
                Self::Chain(stream) => stream.reset(),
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
    fn a_restarted_stream_is_as_new_after_its_input() {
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
                new.set_segment(input);
                assert!(stream == new, "{level}");
                assert!(w == BitWriter::new(), "{level}");
            }
        }
    }

    #[cfg(feature = "std")]
    #[test]
    fn a_reset_stream_is_as_new() {
        let text = sample(150_000, 15);
        let digits: Vec<u8> = sample(90_001, 16).iter().map(|b| b & 3).collect();
        for level in 1..=9 {
            let mut stream = Any::new(level);
            let (mut w, mut out) = (BitWriter::new(), Vec::new());
            for (input, before) in [
                (&text, &digits[..]),
                (&digits, &text[..100]),
                (&text, &[]),
                (&digits, &text[..WSIZE - 1]),
                (&digits, &text[..WSIZE]),
            ] {
                stream.write(input, &mut w, &mut out);
                stream.flush(&mut w, &mut out);
                stream.reset();
                stream.set_segment(before);
                let mut new = Any::new(level);
                new.set_segment(before);
                assert!(stream == new, "{level} {}", before.len());
            }
        }
    }

    /// Lengths around the ones up to which a reset clears single entries.
    #[cfg(feature = "std")]
    #[test]
    fn a_stream_can_be_reset_at_any_point() {
        let text = sample(1 << 16, 18);
        let digits: Vec<u8> = text.iter().map(|b| b & 3).collect();
        let mixed: Vec<u8> = (0..text.len())
            .map(|i| if i / 700 % 2 == 0 { text[i] } else { digits[i] })
            .collect();
        for level in 1..=9 {
            let new = Any::new(level);
            let mut stream = new.clone();
            for input in [&text, &digits, &mixed] {
                for len in [
                    0,
                    1,
                    3,
                    4,
                    9,
                    300,
                    2000,
                    SHORT_RESET - 1,
                    SHORT_RESET,
                    SHORT_RESET + 1,
                    20_000,
                    40_000,
                    50_000,
                    1 << 16,
                ] {
                    for (before, flush, finish) in [
                        (0, 0, true),
                        (0, len / 2, true),
                        (0, 0, false),
                        (0, len / 3, false),
                        (len / 2, 0, false),
                        (len / 2, len / 4, true),
                    ] {
                        let (mut w, mut out) = (BitWriter::new(), Vec::new());
                        let (before, rest) = input[..len].split_at(before);
                        stream.set_dictionary(before);
                        for piece in rest.chunks(777) {
                            stream.write(piece, &mut w, &mut out);
                            if flush > 0 && stream.end() >= flush {
                                stream.flush(&mut w, &mut out);
                            }
                        }
                        if finish {
                            stream.finish(&mut w, &mut out);
                        }
                        stream.reset();
                        assert!(stream == new, "{level} {len} {flush} {finish}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_segment_needs_a_whole_window_before_it() {
        let before = sample(WSIZE + 5, 17);
        for level in 1..=9 {
            for len in [0, 1, 10_000, WSIZE - 1, WSIZE, WSIZE + 5] {
                let (mut segment, mut stream) = (Any::new(level), Any::new(level));
                segment.set_segment(&before[..len]);
                stream.set_dictionary(&before[..len]);
                // Level 1 predicts nothing.
                let same = level == 1 || len < WSIZE;
                assert!((segment == stream) == same, "{level} {len}");
            }
            let (mut segment, mut stream) = (Any::new(level), Any::new(level));
            segment.set_segment(&before);
            stream.set_segment(&before[5..]);
            assert!(segment == stream, "{level}");
        }
    }

    #[test]
    fn the_first_block_of_a_segment_is_shorter() {
        // Noise: a few short matches move the end of a block a little.
        let mut state = 9u32;
        let input: Vec<u8> = (0..WSIZE + 5 * BLOCK_BYTES)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            })
            .collect();
        for (before, first) in [(0, BLOCK_BYTES), (100, BLOCK_BYTES), (WSIZE, FIRST_BLOCK)] {
            let (before, input) = input.split_at(before);
            let mut stream = Stream::new(Chain::new(Level::DEFAULT.config()));
            stream.set_segment(before);
            let (mut w, mut out) = (BitWriter::new(), Vec::new());
            let mut starts = vec![stream.window.block_start];
            for piece in input.chunks(5000) {
                stream.write(piece, &mut w, &mut out);
                starts.push(stream.window.block_start);
            }
            starts.dedup();
            assert!((starts[1] - starts[0]).abs_diff(first) < 10);
            for ends in starts[1..].windows(2) {
                assert!((ends[1] - ends[0]).abs_diff(BLOCK_BYTES) < 10);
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
