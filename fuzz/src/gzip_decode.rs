//! `gzip_decode`: the gzip decoders over any bytes.

use titanium_press::deflate::InflateOptions;
use titanium_press::gzip::{self, GzipOptions};

use crate::input::Input;
use crate::stream::{
    MAX_REENCODE, MAX_STREAM, check_agree, check_limit_boundary, decode_split, inflate_options,
    level,
};

/// Decodes the rest of the input as a gzip stream with [`GzipOptions`]
/// from the input, one-shot and with a [`gzip::Decoder`] over fuzzed
/// input pieces and output slices, and checks that both give the same
/// output or the same error, within the output limit, and that the first
/// header respects the field limits. Decoded data must decode the same at
/// an output limit of exactly its length, fail one byte below it, and
/// round-trip through a [`gzip::Encoder`] given the first member's header
/// fields, which must read back unchanged.
///
/// Input: options (see `stream::inflate_options`), the multi-member bit,
/// three bytes for the extra, name and comment limits (`0xff` for the
/// default), the input piece and output slice sizes (8-bit
/// length-prefixed fields), the level byte, then the stream.
pub fn gzip_decode(data: &[u8]) {
    let mut input = Input::new(data);
    let options = inflate_options(&mut input, data.len());
    let mut gzip_options = GzipOptions {
        multi_member: !input.bool(),
        ..GzipOptions::default()
    };
    for limit in [
        &mut gzip_options.max_extra,
        &mut gzip_options.max_name,
        &mut gzip_options.max_comment,
    ] {
        match input.byte() {
            0xff => {}
            byte => *limit = usize::from(byte),
        }
    }
    let in_sizes = input.short_field();
    let out_sizes = input.short_field();
    let level = level(&mut input);
    let stream = input.rest();
    if stream.len() > MAX_STREAM {
        return;
    }
    let decode = |options: InflateOptions| {
        let one_shot = gzip::decompress_with(stream, &options, &gzip_options);
        if gzip_options == GzipOptions::default() {
            assert_eq!(gzip::decompress(stream, &options), one_shot);
        }
        let mut decoder = gzip::Decoder::with_gzip_options(options, gzip_options);
        let streaming = decode_split(
            &mut decoder,
            stream,
            in_sizes,
            out_sizes,
            options.max_output,
        );
        check_agree(&one_shot, &streaming, options.max_output);
        if let Some(header) = decoder.header() {
            let len = |field: &Option<Vec<u8>>| field.as_ref().map_or(0, Vec::len);
            assert!(len(&header.extra) <= gzip_options.max_extra);
            assert!(len(&header.name) <= gzip_options.max_name);
            assert!(len(&header.comment) <= gzip_options.max_comment);
        }
        (one_shot, decoder.header().cloned())
    };
    let (Ok(decoded), Some(header)) = decode(options) else {
        return;
    };
    check_limit_boundary(&decoded, |max_output| {
        decode(InflateOptions {
            max_output,
            ..options
        })
        .0
    });
    if decoded.len() > MAX_REENCODE {
        return;
    }
    let mut builder = gzip::Encoder::builder()
        .mtime(header.mtime)
        .os(header.os)
        .header_crc(header.header_crc);
    // A decoded name or comment ends at its zero byte, so holds none.
    if let Some(name) = &header.name {
        builder = builder.name(name).unwrap();
    }
    if let Some(comment) = &header.comment {
        builder = builder.comment(comment).unwrap();
    }
    let mut encoder = builder.build(level);
    let mut encoded = Vec::new();
    encoder.write(&decoded, &mut encoded);
    encoder.finish(&mut encoded);
    let mut decoder = gzip::Decoder::new();
    let again = decode_split(&mut decoder, &encoded, in_sizes, out_sizes, None);
    assert!(again.as_deref() == Ok(&decoded[..]), "{level:?}");
    let back = decoder.header().unwrap();
    assert_eq!(
        (
            back.mtime,
            back.os,
            back.header_crc,
            &back.name,
            &back.comment
        ),
        (
            header.mtime,
            header.os,
            header.header_crc,
            &header.name,
            &header.comment
        )
    );
}
