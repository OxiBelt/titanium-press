//! From a segment of the input to its bytes of the stream.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ops::Range;

use super::command::Command;
use super::finder::Finder;
use super::level::Level;
use super::optimal::Optimal;
use super::parse::Place;
use super::writer::Writer;
use crate::brotli::marker::Marker;
use crate::brotli::window_size;
use crate::dictionary::PreparedDictionary;

/// The first level with an optimal parse.
const OPTIMAL: u8 = 10;
/// The window of these levels, as large as the format allows.
const OPTIMAL_WINDOW_BITS: u32 = 24;
/// The smallest window whose header is short.
const MIN_WINDOW_BITS: u32 = 16;
/// The most bytes by which a segment can get longer, with what is behind it.
/// A meta-block takes at most 6 bytes more than its input, a marker takes at
/// most 21, and the end of the stream takes one.
pub(in crate::brotli) const SEGMENT_OVERHEAD: usize = 32;

/// A fuzzer has short inputs. For its sake, `--cfg fuzzing` makes segments
/// and stripes 1024 times shorter, and windows 256 times.
const FINER: u32 = if cfg!(fuzzing) { 10 } else { 0 };
const FINER_WINDOW: u32 = if cfg!(fuzzing) { 8 } else { 0 };

/// How a level divides the input.
#[derive(Clone, Copy, Debug)]
pub(in crate::brotli) struct Layout {
    /// The binary logarithm of the size of the window.
    pub(in crate::brotli) window_bits: u32,
    /// The input that one meta-block holds. The last one of a stream has
    /// less, and so has one before a flush and the one behind it.
    pub(in crate::brotli) segment: usize,
    /// The length of a stripe, a multiple of that of a segment. No copy
    /// goes back over the start of a stripe.
    pub(in crate::brotli) stripe: usize,
}

impl Layout {
    pub(in crate::brotli) fn new(level: Level) -> Self {
        let window_bits = if level.get() >= OPTIMAL {
            OPTIMAL_WINDOW_BITS
        } else {
            level.settings().window_bits
        };
        // The start of a stripe compresses worse because it has less data in
        // front of it. With at least 4 windows, mostly 8 or more, the output
        // is about 0.1% larger than without stripes. Longer ones would keep
        // fewer threads busy when a stream is decoded.
        let stripe = match level.get() {
            0..5 => 16 << 20,
            5..OPTIMAL => 32 << 20,
            _ => 64 << 20,
        };
        Self {
            window_bits: window_bits - FINER_WINDOW,
            segment: 1 << (20 - FINER),
            stripe: stripe >> FINER,
        }
    }

    /// Leave room for framing between cancellation checks in dcb.
    pub(super) fn for_dcb(level: Level) -> Self {
        let mut layout = Self::new(level);
        layout.segment = layout.segment.min(128 << 10);
        layout
    }

    /// The bytes in front of a segment that it may refer to.
    pub(in crate::brotli) const fn window(&self) -> usize {
        window_size(self.window_bits)
    }
}

/// The parse of a level, with its tables.
enum Parser {
    Search(Finder),
    Optimal(Box<Optimal>),
}

impl Parser {
    fn new(level: Level, window_bits: u32, len: Option<usize>) -> Self {
        // Tables that have room for a window are large enough.
        let len = len.or(Some(1 << window_bits));
        if level.get() >= OPTIMAL {
            Self::Optimal(Box::new(Optimal::new(level, window_bits, len)))
        } else {
            let mut settings = level.settings();
            settings.window_bits = window_bits;
            Self::Search(Finder::new(settings, len))
        }
    }
}

/// Resources borrowed for the duration of a call.
#[derive(Clone, Copy)]
pub(super) struct Context<'a> {
    pub(super) prefix: Option<&'a PreparedDictionary>,
    pub(super) cancel: &'a dyn Fn() -> bool,
}

/// Writes the segments of a stream one after the other, or only some of
/// them.
///
/// The bytes of a segment depend on the segment, on the window in front of
/// it and on its position in the stream, not on the segments that were
/// written before. Every segment ends at a byte boundary. So several of
/// these can write the segments of a stream at the same time.
pub(in crate::brotli) struct Coder {
    level: Level,
    layout: Layout,
    /// The length of the stream if one segment holds all of it. Short
    /// streams need smaller tables.
    len: Option<usize>,
    /// Made for the first segment.
    parser: Option<Parser>,
    writer: Writer,
    commands: Vec<Command>,
    /// The bytes that this coder wrote since the start of the stripe.
    written: usize,
}

impl Coder {
    /// A coder for a stream, or for segments behind the first one.
    pub(in crate::brotli) fn new(level: Level) -> Self {
        Self::with_layout(level, Layout::new(level))
    }

    /// A coder that divides the input in another way than the level does.
    pub(in crate::brotli) fn with_layout(level: Level, layout: Layout) -> Self {
        debug_assert!(layout.stripe.is_multiple_of(layout.segment));
        Self {
            level,
            layout,
            len: None,
            parser: None,
            writer: Writer::new(),
            commands: Vec::new(),
            written: 0,
        }
    }

    pub(in crate::brotli) const fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Gets ready for a segment anywhere in the same input, which starts at
    /// `start`. The last one that this coder wrote ended at `end`. A marker
    /// behind the next segment counts only from the start of that one on.
    #[cfg(feature = "std")]
    pub(in crate::brotli) fn go_to(&mut self, start: usize, end: usize) {
        self.written = 0;
        if start < end {
            // The tables can only go forward. So this is like more input
            // behind `end`, which starts with the same bytes again.
            self.rebase(end);
        }
    }

    /// Writes the header of a stream of `len` bytes, if that is known. It
    /// only matters for a stream of one segment.
    pub(in crate::brotli) fn start(&mut self, len: Option<usize>, out: &mut Vec<u8>) {
        self.len = len.filter(|&len| len <= self.layout.segment);
        let most = self.layout.window_bits;
        let bits = self.len.map_or(most, |len| {
            (MIN_WINDOW_BITS..most)
                .find(|&bits| len <= window_size(bits))
                .unwrap_or(most)
        });
        self.count(out, |coder, out| coder.writer.stream_header(bits, out));
    }

    /// Writes the segments of `input` that `range` covers. It starts and
    /// ends at multiples of the length of a segment, or at the end of the
    /// input.
    pub(super) fn segments(
        &mut self,
        input: &[u8],
        range: Range<usize>,
        out: &mut Vec<u8>,
        prefix: Option<&PreparedDictionary>,
    ) {
        let context = Context {
            prefix,
            cancel: &|| false,
        };
        for start in range.clone().step_by(self.layout.segment) {
            let end = range.end.min(start + self.layout.segment);
            let last = end == input.len();
            self.segment(input, start..end, start as u64, last, out, context);
        }
    }

    /// Writes the segment `data[range]`, which is not empty and starts at
    /// `position` in the stream. In front of it, `data` has the last window
    /// of the stream, or all of the stream if that is shorter.
    ///
    /// The `last` segment also ends the stream. Others end at a byte
    /// boundary, unless they are shorter than a segment is.
    pub(super) fn segment(
        &mut self,
        data: &[u8],
        range: Range<usize>,
        position: u64,
        last: bool,
        out: &mut Vec<u8>,
        context: Context<'_>,
    ) -> bool {
        let (len, before) = (range.len(), out.len());
        let end = position + len as u64;
        // Then the segment itself ends the stream.
        let is_final = last && !self.has_markers(end);
        let front = &data[..range.end];
        if !self.meta_block(data, range, position, is_final, out, context) || (context.cancel)() {
            return false;
        }
        self.written += out.len() - before;
        if is_final {
        } else if last {
            self.finish(front, end, out);
        } else if end.is_multiple_of(self.layout.stripe as u64) {
            self.marker(front, end, out);
        } else if end.is_multiple_of(self.layout.segment as u64) {
            self.flush(out);
        }
        debug_assert!(out.len() - before <= len + SEGMENT_OVERHEAD);
        true
    }

    fn meta_block(
        &mut self,
        data: &[u8],
        range: Range<usize>,
        position: u64,
        is_final: bool,
        out: &mut Vec<u8>,
        context: Context<'_>,
    ) -> bool {
        let Layout {
            window_bits,
            stripe,
            ..
        } = self.layout;
        let place = Place::new(position, stripe as u64, self.layout.window());
        self.commands.clear();
        let parser = self
            .parser
            .get_or_insert_with(|| Parser::new(self.level, window_bits, self.len));
        let Context { prefix, cancel } = context;
        match parser {
            Parser::Search(finder) => {
                finder.parse(data, range.clone(), place, prefix, &mut self.commands);
            }
            Parser::Optimal(optimal) => {
                if !optimal.parse(
                    data,
                    range.clone(),
                    place,
                    prefix,
                    &mut self.commands,
                    cancel,
                ) {
                    return false;
                }
            }
        }
        !cancel()
            && self
                .writer
                .write_checked(
                    data,
                    range,
                    &self.commands,
                    (self.level, cancel),
                    is_final,
                    out,
                )
                .is_some()
    }

    /// Ends at a byte boundary, so that a decoder can decode everything in
    /// front of it.
    pub(in crate::brotli) fn flush(&mut self, out: &mut Vec<u8>) {
        self.count(out, |coder, out| coder.writer.flush(out));
    }

    /// Ends a stream of `position` bytes whose last segment does not do
    /// that. `data` ends with the last bytes of the stream.
    pub(in crate::brotli) fn finish(&mut self, data: &[u8], position: u64, out: &mut Vec<u8>) {
        if self.has_markers(position) {
            self.marker(data, position, out);
        }
        self.writer.finish(out);
    }

    /// Whether a stream of `len` bytes has more than one stripe.
    const fn has_markers(&self, len: u64) -> bool {
        len > self.layout.stripe as u64
    }

    /// Writes the marker at the end of a stripe, `position` bytes behind
    /// the start of the stream. `data` ends there.
    fn marker(&mut self, data: &[u8], position: u64, out: &mut Vec<u8>) {
        let marker = Marker {
            position,
            stripe: 0,
            before: *data.last_chunk().unwrap_or(&[0; 2]),
        };
        self.count(out, |coder, out| {
            coder.writer.metadata(&marker.to_bytes(), out);
        });
        Marker::lengthen_stripe(out, self.written);
        self.written = 0;
    }

    /// Calls `write` and counts what it writes.
    fn count(&mut self, out: &mut Vec<u8>, write: impl FnOnce(&mut Self, &mut Vec<u8>)) {
        let before = out.len();
        write(self, out);
        self.written += out.len() - before;
    }

    /// Tells that the first `by` bytes of the data are gone, so that all
    /// indices are less by as much.
    pub(in crate::brotli) fn rebase(&mut self, by: usize) {
        match &mut self.parser {
            Some(Parser::Search(finder)) => finder.rebase(by),
            Some(Parser::Optimal(optimal)) => optimal.rebase(by),
            None => {}
        }
    }
}
