//! Round trips through the DEFLATE, zlib and gzip encoders and the
//! decoders of this crate, at every level and input split.

#[cfg(test)]
mod roundtrip {
    use titanium_press::deflate::{Deflater, InflateOptions, Level, deflate, inflate};
    use titanium_press::{gzip, zlib};

    fn levels() -> impl Iterator<Item = Level> {
        (0..=9).filter_map(Level::new)
    }

    /// A deterministic xorshift generator.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    fn text(len: usize, rng: &mut Rng) -> Vec<u8> {
        let words: [&[u8]; 12] = [
            b"the",
            b"window",
            b"match",
            b"literal",
            b"block",
            b"of",
            b"stream",
            b"length",
            b"distance",
            b"code",
            b"a",
            b"bit",
        ];
        let mut out = Vec::with_capacity(len + 16);
        while out.len() < len {
            out.extend_from_slice(words[(rng.next() % 12) as usize]);
            out.push(if rng.next().is_multiple_of(10) {
                b'\n'
            } else {
                b' '
            });
        }
        out.truncate(len);
        out
    }

    /// Inputs that exercise the block types and the window boundaries.
    fn corpus() -> Vec<(&'static str, Vec<u8>)> {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let random = |n: usize, rng: &mut Rng| (0..n).map(|_| rng.next() as u8).collect();
        let periodic = |period: usize, n: usize, rng: &mut Rng| -> Vec<u8> {
            let base: Vec<u8> = (0..period).map(|_| rng.next() as u8).collect();
            base.iter().copied().cycle().take(n).collect()
        };
        vec![
            ("empty", Vec::new()),
            ("one byte", vec![0x5a]),
            ("three bytes", b"abc".to_vec()),
            ("zeros", vec![0; 1 << 20]),
            ("random", random(300_000, &mut rng)),
            ("text", text(400_000, &mut rng)),
            ("random 65535", random(65_535, &mut rng)),
            ("random 65536", random(65_536, &mut rng)),
            ("text 16385", text(16_385, &mut rng)),
            ("period 32506", periodic(32_506, 150_000, &mut rng)),
            ("period 32507", periodic(32_507, 150_000, &mut rng)),
            ("period 32768", periodic(32_768, 150_000, &mut rng)),
            ("period 32769", periodic(32_769, 150_000, &mut rng)),
            ("period 40000", periodic(40_000, 150_000, &mut rng)),
            (
                "skewed",
                (0..200_000)
                    .map(|_| (rng.next().trailing_zeros() as u8).min(40))
                    .collect(),
            ),
            // Long hash chains of short matches, and long series of
            // improving matches.
            (
                "two symbols",
                (0..30_000)
                    .map(|_| b"ab"[(rng.next() & 1) as usize])
                    .collect(),
            ),
            ("growing prefixes", growing(&random(258, &mut rng), 100_000)),
            (
                "counter",
                (0..20_000u32)
                    .flat_map(|i| format!("{i:08}\n").into_bytes())
                    .collect(),
            ),
        ]
    }

    /// `#` and the first 1, 2, ..., 258 bytes of `base`, repeated.
    fn growing(base: &[u8], len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len + base.len() + 1);
        let mut n = 1;
        while out.len() < len {
            out.push(b'#');
            out.extend_from_slice(&base[..n]);
            n = n % base.len() + 1;
        }
        out.truncate(len);
        out
    }

    fn chunked(input: &[u8], level: Level, sizes: &[usize]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut deflater = Deflater::new(level);
        let mut rest = input;
        for &size in sizes.iter().cycle() {
            if rest.is_empty() {
                break;
            }
            let (now, later) = rest.split_at(size.min(rest.len()));
            deflater.write(now, &mut out);
            rest = later;
        }
        deflater.finish(&mut out);
        out
    }

    const SEGMENT_LEN: usize = Deflater::SEGMENT_LEN;

    /// The joined outputs of encoders that each compress `count` segments
    /// of `input`, given nothing else but the 32 KiB before them.
    fn joined(input: &[u8], level: Level, count: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut start = 0;
        loop {
            let end = input.len().min(start + count * SEGMENT_LEN);
            let window = &input[start.saturating_sub(32_768)..start];
            let mut deflater = Deflater::with_dictionary(level, window);
            deflater.write(&input[start..end], &mut out);
            if end == input.len() {
                deflater.finish(&mut out);
                return out;
            }
            deflater.flush(&mut out);
            start = end;
        }
    }

    #[test]
    fn segments_compressed_apart_join_into_the_output_of_one_encoder() {
        let mut rng = Rng(0x5bd1_e995);
        // Text, few symbols and noise, so that the blocks are of every
        // type and the predictions and hash keys change on the way.
        let mut input = Vec::new();
        while input.len() < 2 * SEGMENT_LEN + 1 {
            let n = 1 + rng.next() as usize % 200_000;
            match rng.next() % 4 {
                0 => input.extend((0..n).map(|_| b"acgt"[rng.next() as usize % 4])),
                1 => input.extend((0..n).map(|_| rng.next() as u8)),
                _ => input.extend(text(n, &mut rng)),
            }
        }
        // One level of every kind of lazy search.
        for level in [4, 6, 9].into_iter().filter_map(Level::new) {
            let input = &input[..SEGMENT_LEN + 150_000];
            assert!(
                joined(input, level, 1) == deflate(input, level),
                "{level:?}"
            );
        }
        // Both kinds of greedy search, which are fast enough for more. The
        // end of the input ends the last segment, also where another one
        // would start.
        for (level, len) in [
            (1, 2 * SEGMENT_LEN - 1),
            (1, 2 * SEGMENT_LEN),
            (1, 2 * SEGMENT_LEN + 1),
            (2, 2 * SEGMENT_LEN + 1),
        ] {
            let input = &input[..len];
            let level = Level::new(level).unwrap();
            let one = deflate(input, level);
            // With more segments each, one encoder would have them all.
            for count in 1..=(len - 1) / SEGMENT_LEN {
                assert!(
                    joined(input, level, count) == one,
                    "{level:?} {len} {count}"
                );
            }
            assert!(
                chunked(input, level, &[SEGMENT_LEN - 1, 1]) == one,
                "{level:?} {len}"
            );
            let decoded = inflate(&one, &InflateOptions::default());
            assert!(decoded.as_deref() == Ok(input), "{level:?} {len}");
        }
    }

    #[test]
    fn local_key_changes_are_independent_of_write_sizes() {
        let mut rng = Rng(411);
        let mut data = Vec::new();
        for n in [4096, 49151, 49153, 65537] {
            data.extend((0..n).map(|_| (rng.next() % 5) as u8));
            data.extend(text(n, &mut rng));
        }
        for level in levels() {
            let whole = deflate(&data, level);
            let pieces = chunked(&data, level, &[1, 255, 256, 265, 266, 267, 4095, 32769]);
            assert_eq!(pieces, whole, "{level:?}");
            assert_eq!(inflate(&pieces, &InflateOptions::default()).unwrap(), data);
        }
    }

    #[test]
    fn flush_and_dictionary_survive_local_key_changes() {
        let mut rng = Rng(91);
        let dictionary = text(40_000, &mut rng);
        let mut data = dictionary[10_000..].to_vec();
        data.extend((0..52_000).map(|_| (rng.next() % 4) as u8));
        data.extend(text(49_153, &mut rng));
        for level in [Level::DEFAULT, Level::BEST] {
            let encode = |piece| {
                let mut stream = zlib::Encoder::with_dictionary(level, &dictionary);
                let mut out = Vec::new();
                let mut start = 0;
                for end in [29_999, 30_001, 49_151, 49_153, 81_999, 82_003, data.len()] {
                    for chunk in data[start..end].chunks(piece) {
                        stream.write(chunk, &mut out);
                    }
                    stream.flush(&mut out);
                    start = end;
                }
                stream.finish(&mut out);
                out
            };
            let packed = encode(127);
            assert_eq!(packed, encode(data.len()), "{level:?}");
            let options = InflateOptions::default();
            assert_eq!(
                zlib::decompress_with_dictionary(&packed, &dictionary, &options).unwrap(),
                data
            );
        }
    }

    #[test]
    fn deflate_round_trips() {
        let options = InflateOptions::default();
        for (name, input) in corpus() {
            for level in levels() {
                let compressed = deflate(&input, level);
                let decoded = inflate(&compressed, &options);
                assert_eq!(decoded.unwrap(), input, "{name} {level:?}");
            }
        }
    }

    #[test]
    fn output_does_not_depend_on_splitting() {
        for (name, input) in corpus() {
            if input.len() > 200_000 {
                continue;
            }
            for level in levels() {
                let whole = deflate(&input, level);
                for sizes in [&[1usize][..], &[2, 3, 5, 7], &[262, 263], &[65535]] {
                    let split = chunked(&input, level, sizes);
                    assert!(split == whole, "{name} {level:?} {sizes:?}");
                }
            }
        }
    }

    #[test]
    fn sync_flushes_decode() {
        let mut rng = Rng(42);
        let input = text(200_000, &mut rng);
        let options = InflateOptions::default();
        for level in levels() {
            let mut out = Vec::new();
            let mut deflater = Deflater::new(level);
            let mut rest = &input[..];
            while !rest.is_empty() {
                let n = ((rng.next() % 20_000) as usize).min(rest.len());
                deflater.write(&rest[..n], &mut out);
                rest = &rest[n..];
                if rng.next().is_multiple_of(2) {
                    deflater.flush(&mut out);
                    assert_eq!(out[out.len() - 4..], [0, 0, 0xff, 0xff]);
                }
            }
            deflater.finish(&mut out);
            assert_eq!(inflate(&out, &options).unwrap(), input, "{level:?}");
        }
    }

    #[test]
    fn zlib_and_gzip_round_trip() {
        let options = InflateOptions::default();
        for (name, input) in corpus() {
            for level in levels() {
                let z = zlib::compress(&input, level);
                let decoded = zlib::decompress(&z, &options).unwrap();
                assert_eq!(decoded, input, "zlib {name} {level:?}");
                let g = gzip::compress(&input, level);
                let decoded = gzip::decompress(&g, &options).unwrap();
                assert_eq!(decoded, input, "gzip {name} {level:?}");
            }
        }
    }

    #[test]
    fn gzip_header_fields_round_trip() {
        let encoder = gzip::Encoder::builder()
            .mtime(1_700_000_000)
            .os(3)
            .name(b"notes.txt")
            .and_then(|b| b.comment(b"a comment"))
            .unwrap()
            .header_crc(true)
            .build(Level::DEFAULT);
        let mut encoder = encoder;
        let mut out = Vec::new();
        encoder.write(b"header fields", &mut out);
        encoder.finish(&mut out);
        let options = InflateOptions::default();
        let decoded = gzip::decompress(&out, &options).unwrap();
        assert_eq!(decoded, b"header fields");
    }

    #[test]
    fn zlib_dictionary_round_trips() {
        let mut rng = Rng(7);
        let dictionary = text(50_000, &mut rng);
        let input = text(100_000, &mut rng);
        let options = InflateOptions::default();
        for level in levels() {
            let mut encoder = zlib::Encoder::with_dictionary(level, &dictionary);
            let mut out = Vec::new();
            for chunk in input.chunks(3333) {
                encoder.write(chunk, &mut out);
            }
            encoder.finish(&mut out);
            let decoded = zlib::decompress_with_dictionary(&out, &dictionary, &options);
            assert_eq!(decoded.unwrap(), input, "{level:?}");
        }
    }
}
