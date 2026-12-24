use alloc::vec::Vec;

use crate::brotli::encode::writer::Writer;
use crate::brotli::encode::{Command, Level};
use crate::brotli::marker::Marker;

/// A stream whose stripes are written by hand.
pub(in crate::brotli) struct Stream {
    writer: Writer,
    level: Level,
    pub(in crate::brotli) out: Vec<u8>,
    data: Vec<u8>,
    /// Where the current stripe starts in `out`.
    pub(in crate::brotli) start: usize,
}

impl Stream {
    pub(in crate::brotli) fn new(level: u8) -> Self {
        Self::with_window(level, 16)
    }

    pub(in crate::brotli) fn with_window(level: u8, window_bits: u32) -> Self {
        let mut writer = Writer::new();
        let mut out = Vec::new();
        writer.stream_header(window_bits, &mut out);
        Self {
            writer,
            level: Level::new(level).unwrap(),
            out,
            data: Vec::new(),
            start: 0,
        }
    }

    /// Adds a meta-block that makes `data` with `commands`.
    pub(in crate::brotli) fn block(&mut self, data: &[u8], commands: &[Command]) {
        let range = self.data.len()..self.data.len() + data.len();
        self.data.extend_from_slice(data);
        self.writer.meta_block(
            &self.data,
            range,
            commands,
            self.level,
            false,
            &mut self.out,
        );
    }

    /// Ends a stripe.
    pub(in crate::brotli) fn marker(&mut self) {
        let marker = Marker {
            position: self.data.len() as u64,
            stripe: 0,
            before: *self.data.last_chunk().unwrap_or(&[0; 2]),
        };
        self.writer.metadata(&marker.to_bytes(), &mut self.out);
        let len = self.out.len() - self.start;
        Marker::lengthen_stripe(&mut self.out, len);
        self.start = self.out.len();
    }

    /// Adds a last meta-block, which is empty.
    pub(in crate::brotli) fn end(&mut self) {
        self.writer.finish(&mut self.out);
    }

    /// Ends the last stripe and the stream. Returns the data and the stream.
    pub(in crate::brotli) fn finish(mut self) -> (Vec<u8>, Vec<u8>) {
        self.marker();
        self.end();
        (self.data, self.out)
    }
}
