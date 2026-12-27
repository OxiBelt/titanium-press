use super::*;
use crate::brotli::encode::tests::by_hand::Stream;
use crate::brotli::encode::tests::{LAYOUTS, cases, longest_sample, random, sample};
use crate::brotli::encode::{Coder, Command, Layout, Level, compress_with};
use crate::brotli::marker::MARKER_LEN;
use crate::brotli::window_size;

const THREE: NonZeroUsize = NonZeroUsize::new(3).unwrap();

/// What several threads make of a stream whose stripes have at least
/// `min_len` bytes. `None` if they leave it to one thread.
fn decode_parallel(input: &[u8], min_len: usize) -> Option<Vec<u8>> {
    decode_stripes(
        input,
        &find_stripes(input, usize::MAX, min_len)?,
        THREE,
        None,
    )
}

#[test]
fn stripes_make_the_data() {
    let data = longest_sample();
    for (level, layout, len) in cases() {
        let data = &data[..len];
        let stream = compress_with(Coder::with_layout(level, layout), data);
        let stripes = find_stripes(&stream, len, layout.stripe);
        let count = stripes.as_ref().map_or(1, Vec::len);
        assert_eq!(count, len.div_ceil(layout.stripe).max(1));
        let Some(stripes) = stripes else {
            continue;
        };
        for (i, stripe) in stripes.iter().enumerate() {
            let start = i * layout.stripe;
            assert_eq!(stripe.output, start..len.min(start + layout.stripe));
        }
        assert_eq!(stripes[count - 1].input.end, stream.len());
        for threads in 1..4 {
            let threads = NonZeroUsize::new(threads).unwrap();
            let out = decode_stripes(&stream, &stripes, threads, None);
            assert!(out.as_deref() == Some(data), "{level:?} {layout:?} {len}");
        }
    }
}

#[test]
fn dictionary_stripes_decode_without_falling_back() {
    let data = sample(100_000).repeat(170);
    let dictionary = Dictionary::new(&data[..4096]).unwrap();
    let options = crate::dcb::EncodeOptions {
        level: Level::FASTEST,
    };
    let wire =
        crate::dcb::compress_parallel_with(&data, &dictionary.prepare(), &options, THREE).unwrap();
    let body = &wire[36..];
    let stripes = find_stripes(body, data.len(), MIN_STRIPE).unwrap();
    assert_eq!(stripes.len(), 2);
    let out = decode_stripes(body, &stripes, THREE, Some(&dictionary));
    assert!(out.as_deref() == Some(data.as_slice()));
    assert!(decode_stripes(body, &stripes, THREE, None).as_deref() != Some(data.as_slice()));
}

#[test]
fn the_function_decodes_like_one_thread() {
    // At level 0 a stripe has 16 MiB.
    let data = sample(100_000).repeat(400);
    let mut stream = crate::brotli::compress(&data, Level::FASTEST);
    let stripes = find_stripes(&stream, data.len(), MIN_STRIPE).unwrap();
    assert_eq!(stripes.len(), 3);
    let options = |max_output| DecodeOptions { max_output };
    let len = data.len() as u64;
    for max in [None, Some(len), Some(len - 1), Some(1 << 20), Some(0)] {
        let expected = decompress(&stream, &options(max));
        assert_eq!(expected.is_ok(), max.is_none_or(|max| max >= len));
        for threads in [1, 2, 8] {
            let threads = NonZeroUsize::new(threads).unwrap();
            let out = decompress_parallel(&stream, &options(max), threads);
            assert!(out == expected, "{max:?} {threads}");
        }
    }
    stream.push(0);
    let out = decompress_parallel(&stream, &options(None), THREE);
    assert_eq!(out, Err(DecodeError::TrailingData));
    stream.truncate(stream.len() - 2);
    let out = decompress_parallel(&stream, &options(None), THREE);
    assert_eq!(out, Err(DecodeError::Truncated));
}

/// Whatever the threads make of a damaged stream is what one thread makes
/// of it.
#[test]
fn damaged_streams_decode_like_with_one_thread() {
    let mut random = random(11);
    for layout in LAYOUTS {
        let data = sample(3 * layout.stripe + 100);
        for level in [1, 5, 9].map(|n| Level::new(n).unwrap()) {
            let stream = compress_with(Coder::with_layout(level, layout), &data);
            let stripes = find_stripes(&stream, usize::MAX, layout.stripe).unwrap();
            let mut decoded = 0;
            for round in 0..300 {
                let mut stream = stream.clone();
                for _ in 0..=random(3) {
                    // Mostly near a marker, or in the last bytes.
                    let end = stripes[random(stripes.len())].input.end;
                    let at = match round % 3 {
                        0 => random(stream.len()),
                        _ => end - 1 - random(end.min(2 * MARKER_LEN)),
                    };
                    let at = at.min(stream.len() - 1);
                    match random(4) {
                        0 => stream[at] ^= 1 << random(8),
                        1 => stream[at] = random(256) as u8,
                        2 => stream[at] = stream[at].wrapping_add(1),
                        _ => {
                            stream.remove(at);
                        }
                    }
                }
                if let Some(out) = decode_parallel(&stream, 1) {
                    let expected = decompress(&stream, &DecodeOptions::default());
                    assert!(
                        expected.as_ref() == Ok(&out),
                        "{level:?} {layout:?} {round}"
                    );
                    decoded += 1;
                }
            }
            // The last two bytes of the last marker do not matter, nor does
            // one in a literal.
            assert!((1..150).contains(&decoded), "{decoded}");
        }
    }
}

/// Ends the stream. Checks what one thread makes of it, and returns whether
/// several ones do not leave it to one.
fn decodes_in_parallel(stream: Stream) -> bool {
    let (data, out) = stream.finish();
    let expected = decompress(&out, &DecodeOptions::default());
    assert!(expected == Ok(data));
    let out = decode_parallel(&out, 1);
    assert!(out.is_none() || out == expected.ok());
    out.is_some()
}

/// A command with a distance code and a copy from the window.
fn copy(insert: u32, copy: u32, distance: u32) -> Command {
    Command {
        insert,
        copy,
        output: copy,
        distance,
    }
}

const LITERALS: Command = Command {
    insert: 600,
    copy: 0,
    output: 0,
    distance: 0,
};

/// 600 bytes that compress, with no copy.
fn text(seed: u64) -> Vec<u8> {
    let mut random = random(seed);
    (0..600).map(|_| b"etaoin sh"[random(9)]).collect()
}

/// A stream of two stripes, the second one with a copy that has this
/// distance, given as a distance code behind `insert` literals.
fn with_copy(insert: u32, code: u32, distance: usize) -> bool {
    let first = text(3);
    let mut stream = Stream::new(1);
    // The last distances behind the first stripe are 8, 7, 6 and 5.
    let mut data = first.clone();
    let mut commands = vec![copy(600, 9, 5 + 15)];
    for distance in 5..9 {
        if distance > 5 {
            commands.push(copy(0, 9, distance as u32 + 15));
        }
        for _ in 0..9 {
            data.push(data[data.len() - distance]);
        }
    }
    stream.block(&data, &commands);
    stream.marker();
    let mut whole = data.clone();
    whole.extend_from_slice(&text(4)[..insert as usize]);
    for _ in 0..20 {
        whole.push(whole[whole.len() - distance]);
    }
    let rest = 600 - insert;
    whole.extend_from_slice(&text(5)[..rest as usize]);
    let commands = [
        copy(insert, 20, code),
        Command {
            insert: rest,
            ..LITERALS
        },
    ];
    stream.block(&whole[data.len()..], &commands);
    decodes_in_parallel(stream)
}

#[test]
fn a_stripe_may_not_need_what_is_in_front_of_it() {
    // Copies from the stripe itself.
    assert!(with_copy(100, 100 + 15, 100));
    assert!(with_copy(100, 1 + 15, 1));
    // One that starts in front of it, by a byte or by a lot.
    assert!(!with_copy(100, 101 + 15, 101));
    assert!(!with_copy(100, 400 + 15, 400));
    assert!(!with_copy(0, 1 + 15, 1));
}

#[test]
fn a_stripe_may_not_use_the_distances_in_front_of_it() {
    // All of them lead into the stripe.
    for (code, distance) in [
        (0, 8),
        (1, 7),
        (2, 6),
        (3, 5),
        (4, 7),
        (5, 9),
        (8, 5),
        (9, 11),
        (10, 6),
        (15, 10),
    ] {
        assert!(!with_copy(100, code, distance), "{code}");
        // A new distance is as good as a short code.
        assert!(with_copy(100, distance as u32 + 15, distance));
    }
}

#[test]
fn words_of_the_dictionary_do_not_need_the_data_in_front() {
    let mut stream = Stream::new(1);
    let first = text(6);
    stream.block(&first, &[LITERALS]);
    stream.marker();
    // Distances of words start behind all output, not behind the stripe.
    let mut second = b"time".to_vec();
    second.extend_from_slice(&text(7));
    let word = copy(0, 4, 600 + 1 + 15);
    stream.block(&second, &[word, LITERALS]);
    assert!(decodes_in_parallel(stream));
}

#[test]
fn the_codes_of_the_first_literals_depend_on_the_bytes_in_the_marker() {
    // Literals that are all but known from the two before them.
    let data: Vec<u8> = (0..6000usize)
        .map(|i| {
            if i % 5 < 2 {
                b'0' + (i % 5) as u8
            } else {
                b'a' + (i * i % 3) as u8
            }
        })
        .collect();
    let literals = |insert| [Command { insert, ..LITERALS }];
    let mut stream = Stream::new(5);
    stream.block(&data[..3002], &literals(3002));
    stream.marker();
    let at = stream.out.len();
    stream.block(&data[3002..], &literals(2998));
    let (_, mut out) = stream.finish();
    assert!(decode_parallel(&out, 1).as_ref() == Some(&data));
    // The stream does not change for one thread, but the start of the
    // second stripe is wrong then, or only the marker is.
    for byte in [at - 2, at - 1] {
        for change in [1, 0x20, 0xff] {
            out[byte] ^= change;
            assert!(decompress(&out, &DecodeOptions::default()).as_ref() == Ok(&data));
            assert_eq!(decode_parallel(&out, 1), None);
            out[byte] ^= change;
        }
    }
}

#[test]
fn a_stripe_has_to_end_where_the_next_one_starts() {
    let (a, b) = (text(8), text(9));
    // A marker inside a stored meta-block, whose data looks right.
    let mut stream = Stream::new(0);
    stream.block(&a, &[LITERALS]);
    let marker = Marker {
        position: 700,
        stripe: (stream.out.len() + 3 + 100 + MARKER_LEN) as u32,
        before: [0; 2],
    };
    let mut noise = Vec::new();
    let mut random = random(12);
    noise.extend((0..100).map(|_| random(256) as u8));
    noise.extend_from_slice(&marker.to_bytes());
    noise.extend((0..500).map(|_| random(256) as u8));
    let before = stream.out.len();
    let insert = noise.len() as u32;
    stream.block(&noise, &[Command { insert, ..LITERALS }]);
    let position = stream
        .out
        .windows(4)
        .position(|w| w == &marker.to_bytes()[..4]);
    stream.start = position.unwrap() + MARKER_LEN;
    assert!(stream.start > before);
    // Now the first stripe seems to end in the middle of the block.
    assert!(!decodes_in_parallel(stream));

    // The end of the stream comes before the second stripe.
    let mut stream = Stream::new(0);
    stream.block(&a, &[LITERALS]);
    stream.end();
    stream.marker();
    stream.block(&b, &[LITERALS]);
    let (_, out) = stream.finish();
    assert_eq!(decode_parallel(&out, 1), None);
    let result = decompress(&out, &DecodeOptions::default());
    assert_eq!(result, Err(DecodeError::TrailingData));
}

#[test]
fn the_stream_has_to_end_with_the_last_stripe() {
    let mut random = random(13);
    let mut stream = Stream::new(0);
    // It is stored as it is, so the marker starts with a byte.
    let noise: Vec<u8> = (0..600).map(|_| random(256) as u8).collect();
    stream.block(&noise, &[LITERALS]);
    stream.marker();
    let marker = stream.out.len() - MARKER_LEN;
    stream.block(&text(9), &[LITERALS]);
    let (data, out) = stream.finish();
    let check = |out: &[u8], expected| {
        assert!(decompress(out, &DecodeOptions::default()) == expected);
        assert!(decode_parallel(out, 1) == expected.ok());
    };
    check(&out, Ok(data));

    // The empty meta-block at the end is one of metadata, not the last one.
    let mut open = out.clone();
    *open.last_mut().unwrap() = 0b0110;
    check(&open, Err(DecodeError::Truncated));

    // The marker is in the last meta-block, whose header has one bit more:
    // the bits in front of its length, in one byte, and that of 18 bytes.
    let mut closed = out;
    let header = &mut closed[marker - 2..marker];
    assert_eq!(header, (0b01_0110 | 17_u16 << 6).to_le_bytes());
    header.copy_from_slice(&(0b010_1101 | 17_u16 << 7).to_le_bytes());
    check(&closed, Err(DecodeError::TrailingData));
}

#[test]
fn markers_have_to_fit_together() {
    let layout = Layout {
        window_bits: 10,
        segment: 1000,
        stripe: 2000,
    };
    let data = sample(5000);
    let stream = compress_with(Coder::with_layout(Level::FASTEST, layout), &data);
    let find = |stream: &[u8]| find_stripes(stream, 5000, 2000);
    let stripes = find(&stream).unwrap();
    assert_eq!(stripes.len(), 3);
    // The output is too long, or a stripe is too short.
    assert_eq!(find_stripes(&stream, 4999, 2000), None);
    assert_eq!(find_stripes(&stream, 5000, 2001), None);
    // Markers: behind the second stripe and at the end.
    let ends = [stripes[1].input.end, stream.len() - 1];
    let change = |end: usize, change: &dyn Fn(&mut Marker)| {
        let mut stream = stream.clone();
        let mut marker = Marker::at_end(&stream[..end]).unwrap();
        change(&mut marker);
        stream[end - MARKER_LEN..end].copy_from_slice(&marker.to_bytes());
        find(&stream)
    };
    for end in ends {
        assert_eq!(change(end, &|_| {}).as_ref(), Some(&stripes));
        for by in [1, u32::MAX, 5_000_000] {
            let other = change(end, &|marker| {
                marker.stripe = marker.stripe.wrapping_add(by)
            });
            assert_eq!(other, None);
        }
        // Not even an endless chain.
        assert_eq!(change(end, &|marker| marker.stripe = 0), None);
        let far = change(end, &|marker| marker.position = u64::MAX);
        assert_eq!(far, None);
    }
    assert_eq!(change(ends[0], &|marker| marker.position = 5001), None);
    assert_eq!(change(ends[0], &|marker| marker.position = 3999), None);
    assert_eq!(change(ends[1], &|marker| marker.position = 3999), None);
    assert!(change(ends[1], &|marker| marker.position = 4000).is_some());
    for len in 0..100 {
        assert_eq!(find(&stream[..len]), None);
    }
}

#[test]
fn a_claim_of_far_more_output_than_input_is_not_believed() {
    let mut stream = Stream::new(0);
    stream.block(&text(1), &[LITERALS]);
    stream.marker();
    stream.block(&text(2), &[LITERALS]);
    let (_, mut stream) = stream.finish();
    let end = stream.len() - 1;
    let most = 1024 * stream.len() + 1023;
    for (position, believed) in [(most, true), (most + 1, false)] {
        let mut marker = Marker::at_end(&stream[..end]).unwrap();
        marker.position = position as u64;
        stream[end - MARKER_LEN..end].copy_from_slice(&marker.to_bytes());
        let stripes = find_stripes(&stream, usize::MAX, 1);
        assert_eq!(stripes.is_some(), believed);
        assert_eq!(decode_parallel(&stream, 1), None);
    }
}

#[test]
fn the_window_is_that_of_the_header() {
    for bits in 10..=24 {
        let (_, out) = Stream::with_window(0, bits).finish();
        assert_eq!(Core::window_of(&out), Some(window_size(bits)));
    }
    assert_eq!(Core::window_of(&[]), None);
    assert_eq!(Core::window_of(&[0x11]), None);
}
