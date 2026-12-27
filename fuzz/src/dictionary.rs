//! The two RFC 9842 codings share a header contract, streaming API,
//! dictionary handles and limits on what each harness takes.

use std::num::{NonZeroU64, NonZeroUsize};

use titanium_press::deflate::{DecodeError, Progress};
use titanium_press::dictionary::{Dictionary, Header};
use titanium_press::stream::Encode;
use titanium_press::{Format, dcb, dcz};

use crate::input::{Input, put_field, put_short_field};
use crate::split;
use crate::stream::{Decode, MAX_STREAM, check_agree, check_limit_boundary, decode_split};

/// Most dictionary mutations would invalidate the digest. In one mode
/// attach the correct header to any body. Another mode keeps all bytes,
/// and a third makes a complete stream before changing or truncating it.
struct Case<'a> {
    dictionary: Dictionary,
    flags: u8,
    level: u8,
    limit: u64,
    change: usize,
    sizes: &'a [u8],
    rooms: &'a [u8],
    data: &'a [u8],
}

impl<'a> Case<'a> {
    /// Two control bytes, a 16-bit limit, a 16-bit change position (or
    /// flush mask), the dictionary, input and output sizes and the data.
    fn new(bytes: &'a [u8], format: Format) -> Self {
        let mut input = Input::new(bytes);
        let flags = input.byte();
        let level = input.byte();
        let limit = u64::from(input.u16());
        let change = usize::from(input.u16());
        let dictionary = dictionary(input.field(), format);
        let sizes = input.short_field();
        let rooms = input.short_field();
        Self {
            dictionary,
            flags,
            level,
            limit,
            change,
            sizes,
            rooms,
            data: input.bytes(MAX_STREAM),
        }
    }

    fn max_output(&self) -> u64 {
        if self.flags & 4 != 0 {
            self.limit
        } else {
            1 << 16
        }
    }

    fn threads(&self) -> NonZeroUsize {
        NonZeroUsize::MIN.saturating_add(1 + usize::from(self.level % 3))
    }

    fn stream(&self, format: Format, encoded: impl FnOnce() -> Vec<u8>) -> Vec<u8> {
        let mut stream = match self.flags & 3 {
            0 => self.data.to_vec(),
            1 => {
                let magic = match format {
                    Format::Dcz => &b"\x5e\x2a\x4d\x18\x20\0\0\0"[..],
                    _ => b"\xffDCB",
                };
                [magic, &self.dictionary.digest(), self.data].concat()
            }
            _ => encoded(),
        };
        if self.flags & 8 != 0 && !stream.is_empty() {
            let at = self.change % stream.len();
            stream[at] ^= 1 << (self.level % 8);
        }
        if self.flags & 16 != 0 {
            stream.truncate(self.change % (stream.len() + 1));
        }
        stream
    }

    fn dcz_encode(&self) -> dcz::EncodeOptions {
        let frame_size =
            (self.flags & 32 != 0).then(|| NonZeroU64::new(self.limit.max(1024)).unwrap());
        dcz::EncodeOptions {
            level: dcz::Level::new(i32::from(self.level % 26) - 3).unwrap_or_default(),
            checksum: self.flags & 64 == 0,
            max_window: (self.flags & 128 != 0).then_some(1024 << (self.level % 8)),
            frame_size,
        }
    }

    fn dcb_encode(&self) -> dcb::EncodeOptions {
        dcb::EncodeOptions {
            level: dcb::Level::new(self.level % 12).unwrap(),
        }
    }

    fn dcz_decode(&self) -> dcz::DecodeOptions {
        dcz::DecodeOptions {
            max_output: Some(self.max_output()),
            max_window: if self.flags & 128 != 0 {
                self.limit
            } else {
                8 << 20
            },
        }
    }

    fn dcb_decode(&self) -> dcb::DecodeOptions {
        dcb::DecodeOptions {
            max_output: Some(self.max_output()),
        }
    }

    /// Split writes and flushes. A flush makes all accepted bytes
    /// available without closing the stream.
    fn encode(&self, mut encoder: impl Encode, mut decoder: impl Decode) -> Vec<u8> {
        let mut output = Vec::new();
        let mut fed = 0;
        let mut decoded = Vec::new();
        for (i, piece) in split(self.data, self.sizes).iter().enumerate() {
            encoder.write(piece, &mut output);
            if i < 16 && self.change >> i & 1 != 0 {
                encoder.flush(&mut output);
                let at = decoded.len();
                decoded.resize(encoder.total_in() as usize + 1, 0);
                let p = decoder
                    .decompress(&output[fed..], &mut decoded[at..])
                    .unwrap();
                fed += p.consumed;
                decoded.truncate(at + p.produced);
                assert_eq!(fed, output.len());
                assert!(decoded == self.data[..encoder.total_in() as usize]);
            }
        }
        assert_eq!(encoder.total_in(), self.data.len() as u64);
        encoder.finish(&mut output);
        output
    }
}

pub(crate) fn dictionary(bytes: &[u8], format: Format) -> Dictionary {
    let min = if format == Format::Dcz { 8 } else { 1 };
    let mut data = bytes.to_vec();
    data.resize(min.max(bytes.len()), 0);
    Dictionary::new(&data).unwrap()
}

// Each coding has distinct option and state types. Keep the assertions
// identical while exercising the public constructors and methods directly.
macro_rules! targets {
    ($codec:ident, $format:ident, $decode:ident, $roundtrip:ident, $parallel:ident, $encode:ident) => {
        impl Decode for $codec::Decoder {
            fn decompress(
                &mut self,
                input: &[u8],
                out: &mut [u8],
            ) -> Result<Progress, DecodeError> {
                self.decompress(input, out)
            }
            fn total_out(&self) -> u64 {
                self.total_out()
            }
            fn is_done(&self) -> bool {
                self.is_done()
            }
        }

        pub fn $decode(bytes: &[u8]) {
            let case = Case::new(bytes, Format::$format);
            let dict = &case.dictionary;
            let stream = case.stream(Format::$format, || {
                $codec::compress_with(case.data, &dict.prepare(), &case.$encode()).unwrap()
            });
            let options = case.$decode();
            let whole = $codec::decompress_with(&stream, dict, &options);
            let mut decoder = $codec::Decoder::new(dict.clone(), options).unwrap();
            for _ in 0..2 {
                let split = decode_split(
                    &mut decoder,
                    &stream,
                    case.sizes,
                    case.rooms,
                    options.max_output,
                );
                check_agree(&whole, &split, options.max_output);
                decoder.reset();
            }
            if let Ok(data) = whole {
                check_limit_boundary(&data, |limit| {
                    let mut options = options;
                    options.max_output = limit;
                    $codec::decompress_with(&stream, dict, &options)
                });
            }
        }

        pub fn $roundtrip(bytes: &[u8]) {
            let case = Case::new(bytes, Format::$format);
            let dict = case.dictionary.prepare();
            let options = case.$encode();
            let new = || $codec::Decoder::new(case.dictionary.clone(), Default::default()).unwrap();
            let encoder = $codec::Encoder::new(dict.clone(), options).unwrap();
            let stream = case.encode(encoder, new());
            let header = Header::parse(&stream).unwrap().unwrap();
            assert_eq!(header.verify(Format::$format, &dict), Ok(()));
            assert_eq!(Format::detect(&stream), Some(Format::$format));
            if case.change == 0 {
                let whole = $codec::compress_with(case.data, &dict, &options).unwrap();
                assert!(whole == stream);
            }
            let decoded = $codec::decompress(&stream, dict.bytes());
            assert!(decoded.as_deref() == Ok(case.data));
            let split = decode_split(&mut new(), &stream, case.sizes, case.rooms, None);
            assert!(split.as_deref() == Ok(case.data));
            let mut changed = stream;
            changed[header.header_len - 1] ^= 1;
            let mut output = [0xa5; 8];
            let mismatch = titanium_press::dictionary::DictionaryError::Mismatch;
            assert_eq!(
                new().decompress(&changed, &mut output),
                Err(mismatch.into())
            );
            assert_eq!(output, [0xa5; 8]);
        }

        pub fn $parallel(bytes: &[u8]) {
            let case = Case::new(bytes, Format::$format);
            let dict = &case.dictionary;
            let threads = case.threads();
            let stream = case.stream(Format::$format, || {
                let options = case.$encode();
                let prepared = dict.prepare();
                let one = $codec::compress_with(case.data, &prepared, &options).unwrap();
                let many = $codec::compress_parallel_with(case.data, &prepared, &options, threads)
                    .unwrap();
                assert!(one == many);
                one
            });
            let options = case.$decode();
            let one = $codec::decompress_with(&stream, dict, &options);
            let many = $codec::decompress_parallel_with(&stream, dict, &options, threads);
            check_agree(&one, &many, options.max_output);
        }
    };
}

targets!(
    dcz,
    Dcz,
    dcz_decode,
    dcz_roundtrip,
    dcz_parallel,
    dcz_encode
);
targets!(
    dcb,
    Dcb,
    dcb_decode,
    dcb_roundtrip,
    dcb_parallel,
    dcb_encode
);

const DICT: &[u8] = b"\x37\xa4\x30\xec a dictionary for the next edition of this resource";

pub(crate) fn seeds() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for (mode, level, change) in [(2, 1, 0), (2 | 32, 4, 3), (2 | 4 | 128, 7, 0), (10, 2, 41)] {
        let mut bytes = vec![mode, level, 8, 0, 0, change];
        put_field(&mut bytes, DICT);
        put_short_field(&mut bytes, &[1, 7, 25, 4, 3]);
        put_short_field(&mut bytes, &[0, 3, 201]);
        bytes.extend(DICT.repeat(400));
        seeds.push(bytes);
    }
    for container in [3, 4] {
        let stream = sample(container, DICT, false);
        let header_len = Header::parse(&stream).unwrap().unwrap().header_len;
        for mode in [0, 1] {
            let mut bytes = vec![mode, 1, 0, 0, 0, 0];
            put_field(&mut bytes, DICT);
            put_short_field(&mut bytes, &[3, 4, 7, 20, 2, 1]);
            put_short_field(&mut bytes, &[0, 1, 255]);
            let skip = if mode == 0 { 0 } else { header_len };
            bytes.extend_from_slice(&stream[skip..]);
            seeds.push(bytes);
        }
    }
    seeds
}

fn sample(container: u8, dict: &[u8], encode: bool) -> Vec<u8> {
    let data = dict.repeat(8);
    if encode {
        data
    } else if container == 3 {
        dcz::compress(&data, dict).unwrap()
    } else {
        dcb::compress(&data, dict).unwrap()
    }
}

pub(crate) fn io_seeds() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for container in [3, 4] {
        for encode in [false, true] {
            let mut seed = vec![container, u8::from(encode), 0, 0, 3];
            for errors in [0x55, 0xaa] {
                put_short_field(&mut seed, &[1, 31, 13]);
                seed.push(errors);
            }
            seed.extend([1, 5]);
            put_short_field(&mut seed, DICT);
            seed.extend(sample(container, DICT, encode));
            seeds.push(seed);
        }
    }
    seeds
}

/// Reuse one pool after dropping unfinished streams, changing both the
/// dictionary and the coding between uses.
pub(crate) fn pool_seed() -> Vec<u8> {
    let mut seed = vec![2];
    for mode in [2, 3, 0, 1] {
        for container in [3, 4] {
            let dict = &DICT[usize::from(mode)..];
            seed.extend([container, mode]);
            put_short_field(&mut seed, &[1, 16, 0]);
            put_short_field(&mut seed, dict);
            let encode = mode & 1 == 0;
            if encode {
                seed.push(5);
            } else {
                put_short_field(&mut seed, &[1, 9]);
            }
            put_field(&mut seed, &sample(container, dict, encode));
        }
    }
    seed
}
