//! `format_detect`: [`Format::detect`] over any bytes.

use titanium_press::Format;
use titanium_press::dictionary::Header;

/// Checks that detection depends only on the leading
/// [`Format::DETECT_LEN`] bytes, that a detected format is one with a
/// fixed prefix (never raw DEFLATE or Brotli), and that format names round
/// trip.
pub fn format_detect(data: &[u8]) {
    let detected = Format::detect(data);
    let head = &data[..data.len().min(Format::DETECT_LEN)];
    assert_eq!(detected, Format::detect(head));
    if let Ok(Some(header)) = Header::parse(data) {
        assert_eq!(detected, Some(header.format));
        let len = if header.format == Format::Dcz { 40 } else { 36 };
        assert_eq!(header.header_len, len);
        assert_eq!(header.digest, data[len - 32..len]);
        assert_eq!(Header::parse(&data[..len - 1]), Ok(None));
    }
    if let Some(format) = detected {
        assert!(!matches!(format, Format::Deflate | Format::Brotli));
        assert_eq!(format.name().parse(), Ok(format));
    }
    // Every input parses as a format name or fails cleanly.
    if let Ok(name) = core::str::from_utf8(data)
        && let Ok(format) = name.parse::<Format>()
    {
        assert_eq!(format.name(), name);
    }
}

pub(crate) fn seeds() -> Vec<Vec<u8>> {
    [
        &b""[..],
        b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\x03",
        b"\x78\x9c\x03\x00\x00\x00\x00\x01",
        b"\x28\xb5\x2f\xfd\x24\x00\x01\x00\x00",
        b"\xfd7zXZ\x00\x00\x04\xe6\xd6\xb4\x46",
        b"BZh91AY&SY",
        b"\x04\x22\x4d\x18\x64\x40\xa7",
        b"gzip",
        b"zstd",
        b"dcb",
        b"dcz",
        b"\xffDCB",
        b"\x5e\x2a\x4d\x18\x20\0\0\0",
    ]
    .iter()
    .map(|s| s.to_vec())
    .collect()
}
