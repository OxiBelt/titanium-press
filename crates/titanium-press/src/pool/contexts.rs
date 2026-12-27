//! The pool of contexts: the allocations of encoders and decoders that are
//! used for one stream after another.

mod dictionary;
use crate::{dcb, dcz};
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;
use core::mem;
use dictionary::{Kind, Scratch};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;

use super::{Decoding, Encoding, processors};
use crate::deflate::{DecodeError, Deflater, Inflater, Level, Progress};
use crate::gzip::{self, GzipOptions};
use crate::zlib;

/// Encoders and decoders that are used for one stream after another.
///
/// A DEFLATE encoder clears about 510 KiB on creation (190 KiB at level 1),
/// which is much of the time that a short input takes. A context from this
/// pool has the allocations of an earlier one where there is one, and
/// otherwise its own. Except for the time, it cannot be told from a new
/// one: it gives the bytes, or the error, of a new one, and nothing of
/// the earlier stream can get into the next.
///
/// To take a context never waits: the pool limits only how many contexts
/// it keeps that are not in use. How many are in use at the same time is up
/// to the caller, for example with a [`QueryPool`](super::QueryPool).
/// Cloning gives another handle to the same pool.
///
/// An idle DEFLATE-family context takes up to 640 KiB for an encoder and
/// 45 KiB if it is a decoder. It keeps parts of the last stream in memory, at
/// most the last 64 KiB of it, until the next one takes their place.
///
/// ```
/// use titanium_press::deflate::{InflateOptions, Level};
/// use titanium_press::gzip;
/// use titanium_press::pool::{ContextPool, Decoding, Encoding};
///
/// let contexts = ContextPool::default();
/// for message in [&b"hello, world"[..], b"hello again"] {
///     let mut stream = Vec::new();
///     let mut encoder = contexts.encoder(Encoding::Gzip(Level::DEFAULT));
///     encoder.write(message, &mut stream);
///     encoder.finish(&mut stream);
///     assert_eq!(stream, gzip::compress(message, Level::DEFAULT));
///
///     let mut data = [0; 64];
///     let mut decoder = contexts.decoder(Decoding::Gzip(InflateOptions::default()));
///     let progress = decoder.decompress(&stream, &mut data)?;
///     assert_eq!(&data[..progress.produced], message);
/// }
/// # Ok::<(), titanium_press::deflate::DecodeError>(())
/// ```
#[derive(Clone)]
pub struct ContextPool {
    shared: Arc<Shared>,
}

struct Shared {
    byte_limit: usize,
    scratch: Mutex<Scratch>,
    /// The most contexts of each kind that are kept.
    max_idle: usize,
    /// The contexts not in use, the one used last at the end.
    encoders: Mutex<VecDeque<Deflater>>,
    decoders: Mutex<VecDeque<Inflater>>,
}

impl fmt::Debug for ContextPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextPool")
            .field("max_idle", &self.shared.max_idle)
            .field("idle_encoders", &lock(&self.shared.encoders).len())
            .field("idle_decoders", &lock(&self.shared.decoders).len())
            .finish()
    }
}

impl Default for ContextPool {
    /// A pool that keeps up to as many encoders, and as many decoders, as
    /// the system has processors.
    fn default() -> Self {
        Self::new(processors().get())
    }
}

/// Locks `mutex`. No code that can panic runs with the lock.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps `context` for later, instead of the oldest one if there are
/// already `max` of them.
fn keep<T>(idle: &Mutex<VecDeque<T>>, max: usize, context: T) {
    // The next user might meet a state that no method leaves behind.
    if max == 0 || thread::panicking() {
        return;
    }
    let mut idle = lock(idle);
    let oldest = if idle.len() >= max {
        idle.pop_front()
    } else {
        None
    };
    idle.push_back(context);
    // Gives its memory back after the lock.
    drop(idle);
    drop(oldest);
}

impl ContextPool {
    /// Keep up to `max_idle` idle encoders and as many idle decoders for
    /// each of two groups, DEFLATE and dictionary codings. The latter
    /// share a 64 MiB budget. See [`Self::with_dictionary_budget`].
    /// Zero disables reuse.
    #[must_use]
    pub fn new(max_idle: usize) -> Self {
        Self::with_dictionary_budget(max_idle, 64 << 20)
    }

    /// Limits idle dcz and dcb buffers to `bytes` in total, and
    /// `max_idle` per direction across those codecs. Zero disables reuse.
    /// The DEFLATE family has separate counts. Active operations, queued
    /// inputs and caller-owned dictionaries are outside this budget.
    /// Old bytes may remain in storage but are inaccessible to later jobs.
    #[must_use]
    pub fn with_dictionary_budget(max_idle: usize, bytes: usize) -> Self {
        Self {
            shared: Arc::new(Shared {
                max_idle,
                byte_limit: bytes,
                scratch: Mutex::default(),
                encoders: Mutex::default(),
                decoders: Mutex::default(),
            }),
        }
    }

    /// An encoder for a new stream.
    #[must_use]
    pub fn encoder(&self, encoding: Encoding) -> ContextEncoder {
        let level = encoding.level();
        let deflater = self.deflater(level);
        ContextEncoder {
            codec: match encoding {
                Encoding::Deflate(_) => Encoder::Deflate(deflater),
                Encoding::Zlib(_) => Encoder::Zlib(zlib::Encoder::with_deflater(deflater, level)),
                Encoding::Gzip(_) => Encoder::Gzip(gzip::Encoder::with_deflater(deflater, level)),
            },
            contexts: self.clone(),
        }
    }

    /// A decoder for a new stream.
    #[must_use]
    pub fn decoder(&self, decoding: Decoding) -> ContextDecoder {
        let options = decoding.options();
        let idle = lock(&self.shared.decoders).pop_back();
        let inflater = match idle {
            Some(mut inflater) => {
                inflater.reset_to(options);
                inflater
            }
            None => Inflater::with_options(options),
        };
        ContextDecoder {
            codec: Some(Decoder::new(decoding, inflater)),
            contexts: self.clone(),
        }
    }

    fn deflater(&self, level: Level) -> Deflater {
        let mut idle = lock(&self.shared.encoders);
        // The one used last is the most likely to be in a cache.
        let found = idle.iter().rposition(|d| d.has_tables_for(level));
        let deflater = found.and_then(|i| idle.remove(i));
        drop(idle);
        match deflater {
            Some(mut deflater) => {
                deflater.reset(level);
                deflater
            }
            None => Deflater::new(level),
        }
    }
}

#[derive(Debug)]
enum Encoder {
    Dcz(Box<dcz::Encoder>),
    Dcb(Box<dcb::Encoder>),
    Deflate(Deflater),
    Zlib(zlib::Encoder),
    Gzip(gzip::Encoder),
}

/// A streaming encoder from a [`ContextPool`], which it goes back to when
/// it is finished or dropped.
///
/// It works as [`Deflater`], [`zlib::Encoder`](crate::zlib::Encoder) or
/// [`gzip::Encoder`](crate::gzip::Encoder) without a dictionary or header
/// fields, or as a dictionary encoder for `dcz` or `dcb`. It implements
/// [`stream::Encode`](crate::stream::Encode).
#[derive(Debug)]
pub struct ContextEncoder {
    codec: Encoder,
    contexts: ContextPool,
}

/// Calls a method of the encoder or decoder in an enum.
macro_rules! each {
    ($kind:ident, $codec:expr, $c:ident => $call:expr) => {
        match $codec {
            $kind::Dcz($c) => $call,
            $kind::Dcb($c) => $call,
            $kind::Deflate($c) => $call,
            $kind::Zlib($c) => $call,
            $kind::Gzip($c) => $call,
        }
    };
}

impl ContextEncoder {
    /// Compresses `input`, appending the bytes completed so far to
    /// `output`. Some input may stay buffered until a later call.
    pub fn write(&mut self, input: &[u8], output: &mut Vec<u8>) {
        self.write_checked(input, output, &|| false);
    }

    pub(super) fn write_checked(
        &mut self,
        input: &[u8],
        output: &mut Vec<u8>,
        cancel: &dyn Fn() -> bool,
    ) -> bool {
        match &mut self.codec {
            Encoder::Dcz(e) => return e.write_checked(input, output, cancel),
            Encoder::Dcb(e) => return e.write_checked(input, output, cancel),
            Encoder::Deflate(e) => e.write(input, output),
            Encoder::Zlib(e) => e.write(input, output),
            Encoder::Gzip(e) => e.write(input, output),
        }
        true
    }

    /// Appends what a decoder needs to decode all input so far.
    pub fn flush(&mut self, output: &mut Vec<u8>) {
        each!(Encoder, &mut self.codec, c => c.flush(output));
    }

    /// Ends the stream, appending the rest of it to `output`, and gives the
    /// context back.
    pub fn finish(mut self, output: &mut Vec<u8>) {
        self.finish_checked(output, &|| false);
    }

    pub(super) fn finish_checked(
        &mut self,
        output: &mut Vec<u8>,
        cancel: &dyn Fn() -> bool,
    ) -> bool {
        match &mut self.codec {
            Encoder::Dcz(e) => return e.finish_checked(output, cancel),
            Encoder::Dcb(e) => return e.finish_checked(output, cancel),
            Encoder::Deflate(e) => e.end(output),
            Encoder::Zlib(e) => e.end(output),
            Encoder::Gzip(e) => e.end(output),
        }
        true
    }

    /// The number of input bytes written so far.
    #[must_use]
    pub fn total_in(&self) -> u64 {
        each!(Encoder, &self.codec, c => c.total_in())
    }
}

impl Drop for ContextEncoder {
    fn drop(&mut self) {
        // An encoder of level 0 has no allocation yet.
        let empty = Encoder::Deflate(Deflater::new(Level::NONE));
        let deflater = match mem::replace(&mut self.codec, empty) {
            Encoder::Dcz(e) => return self.contexts.put_buffer(Kind::DczEncode, e.recycle()),
            Encoder::Dcb(e) => return self.contexts.put_buffer(Kind::DcbEncode, e.recycle()),
            Encoder::Deflate(deflater) => deflater,
            Encoder::Zlib(encoder) => encoder.into_deflater(),
            Encoder::Gzip(encoder) => encoder.into_deflater(),
        };
        if deflater.has_tables() {
            let shared = &self.contexts.shared;
            keep(&shared.encoders, shared.max_idle, deflater);
        }
    }
}

#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "one value per stream, which a box would allocate each time"
)]
enum Decoder {
    Dcz(Box<dcz::Decoder>),
    Dcb(Box<dcb::Decoder>),
    Deflate(Inflater),
    Zlib(zlib::Decoder),
    Gzip(gzip::Decoder),
}

impl Decoder {
    /// A decoder on top of a new or reset `inflater`.
    fn new(decoding: Decoding, inflater: Inflater) -> Self {
        match decoding {
            Decoding::Deflate(_) => Self::Deflate(inflater),
            Decoding::Zlib(options) => Self::Zlib(zlib::Decoder::with_inflater(inflater, options)),
            Decoding::Gzip(options) => Self::Gzip(gzip::Decoder::with_inflater(
                inflater,
                options,
                GzipOptions::default(),
            )),
        }
    }
}

/// A streaming decoder from a [`ContextPool`], which it goes back to when
/// it is dropped.
///
/// It works as [`Inflater`], [`zlib::Decoder`](crate::zlib::Decoder) or
/// [`gzip::Decoder`](crate::gzip::Decoder) without a dictionary and with the
/// default [`GzipOptions`], or as a dictionary decoder for `dcz` or `dcb`.
/// It implements
/// [`stream::Decode`](crate::stream::Decode).
#[derive(Debug)]
pub struct ContextDecoder {
    /// Always there until the drop.
    codec: Option<Decoder>,
    contexts: ContextPool,
}

impl ContextDecoder {
    /// Decodes from `input` into `output`; see
    /// [`Inflater::decompress`].
    ///
    /// # Errors
    ///
    /// A [`DecodeError`] for malformed input or an exceeded output limit.
    /// Every later call returns it again.
    pub fn decompress(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        let codec = self.codec.as_mut().ok_or(DecodeError::Truncated)?;
        each!(Decoder, codec, c => c.decompress(input, output))
    }

    /// Whether the input so far ends with a complete stream.
    #[must_use]
    pub fn is_done(&self) -> bool {
        (self.codec.as_ref()).is_some_and(|codec| each!(Decoder, codec, c => c.is_done()))
    }

    /// Reads on for gzip and `dcz`, where another member or frame can
    /// follow, and otherwise until the end of the stream.
    #[must_use]
    pub fn accepts_input(&self) -> bool {
        match &self.codec {
            Some(Decoder::Dcz(decoder)) => decoder.accepts_input(),
            Some(Decoder::Gzip(decoder)) => decoder.accepts_input(),
            _ => !self.is_done(),
        }
    }

    /// The bytes decoded so far.
    #[must_use]
    pub fn total_out(&self) -> u64 {
        (self.codec.as_ref()).map_or(0, |codec| each!(Decoder, codec, c => c.total_out()))
    }
}

impl Drop for ContextDecoder {
    fn drop(&mut self) {
        let inflater = match self.codec.take() {
            Some(Decoder::Dcz(d)) => return self.contexts.put_buffer(Kind::DczDecode, d.recycle()),
            Some(Decoder::Dcb(d)) => return self.contexts.put_buffer(Kind::DcbDecode, d.recycle()),
            Some(Decoder::Deflate(inflater)) => inflater,
            Some(Decoder::Zlib(decoder)) => decoder.into_inflater(),
            Some(Decoder::Gzip(decoder)) => decoder.into_inflater(),
            None => return,
        };
        let shared = &self.contexts.shared;
        keep(&shared.decoders, shared.max_idle, inflater);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deflate::{InflateOptions, Status};

    const DEFAULT: Encoding = Encoding::Gzip(Level::DEFAULT);

    /// The numbers of encoders and decoders that are not in use.
    fn idle(contexts: &ContextPool) -> (usize, usize) {
        let shared = &contexts.shared;
        (lock(&shared.encoders).len(), lock(&shared.decoders).len())
    }

    #[test]
    fn contexts_come_back() {
        let contexts = ContextPool::new(2);
        let decoding = Decoding::Zlib(InflateOptions::default());
        let leases: Vec<_> = (0..3)
            .map(|_| (contexts.encoder(DEFAULT), contexts.decoder(decoding)))
            .collect();
        assert_eq!(idle(&contexts), (0, 0));
        drop(leases);
        assert_eq!(idle(&contexts), (2, 2));
        let encoder = contexts.encoder(Encoding::Deflate(Level::BEST));
        assert_eq!(idle(&contexts), (1, 2));
        encoder.finish(&mut Vec::new());
        assert_eq!(idle(&contexts), (2, 2));

        let contexts = ContextPool::new(0);
        drop((contexts.encoder(DEFAULT), contexts.decoder(decoding)));
        assert_eq!(idle(&contexts), (0, 0));
    }

    #[test]
    fn levels_use_contexts_of_their_kind() {
        let contexts = ContextPool::new(2);
        drop(contexts.encoder(Encoding::Gzip(Level::FASTEST)));
        drop(contexts.encoder(Encoding::Gzip(Level::NONE)));
        // Level 0 has nothing to keep.
        assert_eq!(idle(&contexts).0, 1);
        drop(contexts.encoder(DEFAULT));
        assert_eq!(idle(&contexts).0, 2);
        let fast = contexts.encoder(Encoding::Zlib(Level::FASTEST));
        assert_eq!(idle(&contexts).0, 1);
        let kept = |level| lock(&contexts.shared.encoders)[0].has_tables_for(level);
        assert!(kept(Level::BEST) && !kept(Level::FASTEST));
        // The one that was used before the others goes.
        drop([contexts.encoder(DEFAULT), contexts.encoder(DEFAULT)]);
        drop(fast);
        assert_eq!(idle(&contexts).0, 2);
        assert!(kept(Level::BEST));
    }

    #[test]
    fn an_encoder_can_change_its_level() {
        // Text of a few words in a random order: the levels differ on it.
        let mut state = 7u32;
        let input: Vec<u8> = (0..20_000)
            .flat_map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                [&b"level"[..], b"depth ", b"nice", b" lazy", b"a", b"greed"]
                    [(state >> 16) as usize % 6]
            })
            .copied()
            .collect();
        let contexts = ContextPool::new(1);
        let levels = || (0..=9).filter_map(Level::new);
        let expected: Vec<_> =
            (levels().map(|level| crate::deflate::deflate(&input, level))).collect();
        for (i, first) in levels().enumerate() {
            for (j, second) in levels().enumerate() {
                for (level, expected) in [(first, &expected[i]), (second, &expected[j])] {
                    let mut stream = Vec::new();
                    let mut encoder = contexts.encoder(Encoding::Deflate(level));
                    encoder.write(&input, &mut stream);
                    encoder.finish(&mut stream);
                    assert!(stream == *expected, "{first:?} {second:?}");
                }
            }
        }
    }

    #[test]
    fn a_panic_does_not_give_its_context_back() {
        let contexts = ContextPool::new(2);
        let user = contexts.clone();
        let result = thread::spawn(move || {
            let _encoder = user.encoder(DEFAULT);
            panic!("in the middle of a stream");
        });
        assert!(result.join().is_err());
        assert_eq!(idle(&contexts), (0, 0));
    }

    #[test]
    fn a_decoder_knows_nothing_of_the_stream_before() {
        // The first stream fills the window. The second one is a match with
        // the fixed code, 3 bytes from 1 byte back, at the start.
        let contexts = ContextPool::new(1);
        let secret = vec![b's'; 100_000];
        let stream = crate::deflate::deflate(&secret, Level::DEFAULT);
        let mut output = vec![0; 60_000];
        let options = InflateOptions::default();
        let mut decoder = contexts.decoder(Decoding::Deflate(options));
        let progress = decoder.decompress(&stream, &mut output);
        assert_eq!(progress.map(|p| p.status), Ok(Status::NeedsOutput));
        drop(decoder);
        assert_eq!(idle(&contexts).1, 1);
        let mut decoder = contexts.decoder(Decoding::Deflate(options));
        assert_eq!((decoder.total_out(), decoder.is_done()), (0, false));
        let error = decoder.decompress(&[0x03, 0x02, 0x00], &mut output);
        assert_eq!(error, Err(DecodeError::DistanceTooFarBack));
    }

    #[test]
    fn what_a_decoder_accepts_after_the_end() {
        let contexts = ContextPool::new(1);
        let options = InflateOptions::default();
        for (encoding, decoding, more) in [
            (DEFAULT, Decoding::Gzip(options), true),
            (Encoding::Zlib(Level::BEST), Decoding::Zlib(options), false),
        ] {
            let mut stream = Vec::new();
            let mut encoder = contexts.encoder(encoding);
            encoder.write(b"input", &mut stream);
            assert_eq!(encoder.total_in(), 5);
            encoder.finish(&mut stream);
            let mut decoder = contexts.decoder(decoding);
            assert!(decoder.accepts_input() && !decoder.is_done());
            let progress = decoder.decompress(&stream, &mut [0; 9]);
            assert_eq!(progress.map(|p| p.produced), Ok(5));
            assert_eq!((decoder.is_done(), decoder.accepts_input()), (true, more));
        }
    }
}
