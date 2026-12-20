//! `format_detect`: [`Format::detect`] over any bytes.

use titanium_press::Format;

/// Checks that detection depends only on the leading
/// [`Format::DETECT_LEN`] bytes, that a detected format is one with a
/// fixed prefix (never raw DEFLATE or Brotli), and that format names round
/// trip.
pub fn format_detect(data: &[u8]) {
    let detected = Format::detect(data);
    let head = &data[..data.len().min(Format::DETECT_LEN)];
    assert_eq!(detected, Format::detect(head));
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
