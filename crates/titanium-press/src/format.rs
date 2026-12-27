//! The compressed data formats and their detection by magic bytes.

use core::fmt;
use core::str::FromStr;

/// A compressed data format.
///
/// The names ([`Format::name`]) are the ones the Docker end-to-end tests
/// (`tests/e2e/` in the repository) use; [`FromStr`] parses them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Format {
    /// Raw DEFLATE (RFC 1951), without a container. It has no magic bytes.
    Deflate,
    /// The zlib container around DEFLATE (RFC 1950).
    Zlib,
    /// The gzip container around DEFLATE (RFC 1952).
    Gzip,
    /// Zstandard frames (RFC 8878).
    Zstd,
    /// Brotli (RFC 7932). It has no magic bytes.
    Brotli,
    /// The `.xz` container around LZMA2.
    Xz,
    /// The bzip2 stream format.
    Bzip2,
    /// The LZ4 frame format.
    Lz4,
    /// Dictionary-compressed Zstandard (RFC 9842).
    Dcz,
    /// Dictionary-compressed Brotli (RFC 9842).
    Dcb,
}

/// The magic bytes that start every stream of a format, for the formats
/// with a fixed prefix.
const MAGIC: &[(Format, &[u8])] = &[
    (Format::Dcz, crate::dictionary::DCZ),
    (Format::Dcb, crate::dictionary::DCB),
    (Format::Gzip, &[0x1f, 0x8b]),
    (Format::Zstd, &[0x28, 0xb5, 0x2f, 0xfd]),
    (Format::Xz, &[0xfd, b'7', b'z', b'X', b'Z', 0x00]),
    (Format::Lz4, &[0x04, 0x22, 0x4d, 0x18]),
];

impl Format {
    /// Every format, in declaration order.
    pub const ALL: &'static [Self] = &[
        Self::Deflate,
        Self::Zlib,
        Self::Gzip,
        Self::Zstd,
        Self::Brotli,
        Self::Xz,
        Self::Bzip2,
        Self::Lz4,
        Self::Dcz,
        Self::Dcb,
    ];

    /// The most leading bytes [`Format::detect`] looks at.
    pub const DETECT_LEN: usize = 8;

    /// The format's name, as [`FromStr`] parses it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Deflate => "deflate",
            Self::Zlib => "zlib",
            Self::Gzip => "gzip",
            Self::Zstd => "zstd",
            Self::Brotli => "brotli",
            Self::Xz => "xz",
            Self::Bzip2 => "bzip2",
            Self::Lz4 => "lz4",
            Self::Dcz => "dcz",
            Self::Dcb => "dcb",
        }
    }

    /// The format whose magic bytes start `data`, if any.
    ///
    /// Detection looks at no more than [`Format::DETECT_LEN`] leading
    /// bytes and does not validate the rest of the stream. Raw DEFLATE and
    /// Brotli have no magic bytes and are never detected. A zlib header is
    /// only two bytes with a checksum, so other data starts with one by
    /// chance about once in 500 inputs; it is checked after every other
    /// format.
    #[must_use]
    pub fn detect(data: &[u8]) -> Option<Self> {
        if let Some((format, _)) = MAGIC.iter().find(|(_, magic)| data.starts_with(magic)) {
            return Some(*format);
        }
        if let [b'B', b'Z', b'h', b'1'..=b'9', ..] = data {
            return Some(Self::Bzip2);
        }
        if let [cmf, flg, ..] = *data {
            // CM 8 (DEFLATE), CINFO up to 7 (a 32 KiB window) and FCHECK.
            let header = u16::from_be_bytes([cmf, flg]);
            if cmf & 0x0f == 8 && cmf >> 4 <= 7 && header % 31 == 0 {
                return Some(Self::Zlib);
            }
        }
        None
    }
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The error of parsing an unknown [`Format`] name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseFormatError(());

impl fmt::Display for ParseFormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unknown compression format")
    }
}

impl core::error::Error for ParseFormatError {}

impl FromStr for Format {
    type Err = ParseFormatError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .iter()
            .copied()
            .find(|format| format.name() == name)
            .ok_or(ParseFormatError(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for &format in Format::ALL {
            assert_eq!(format.name().parse(), Ok(format));
            assert_eq!(format.to_string(), format.name());
        }
        assert_eq!("gz".parse::<Format>(), Err(ParseFormatError(())));
        assert_eq!("".parse::<Format>(), Err(ParseFormatError(())));
    }

    #[test]
    fn detects_reference_headers() {
        let cases: &[(&[u8], Option<Format>)] = &[
            // `gzip -n` of an empty input.
            (&[0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00], Some(Format::Gzip)),
            // zlib with the default and the best compression level.
            (&[0x78, 0x9c, 0x03, 0x00], Some(Format::Zlib)),
            (&[0x78, 0xda, 0x03, 0x00], Some(Format::Zlib)),
            (&[0x28, 0xb5, 0x2f, 0xfd, 0x24, 0x00], Some(Format::Zstd)),
            (b"\xfd7zXZ\x00\x00\x04", Some(Format::Xz)),
            (b"BZh91AY&SY", Some(Format::Bzip2)),
            (&[0x04, 0x22, 0x4d, 0x18, 0x64, 0x40], Some(Format::Lz4)),
            (b"", None),
            (b"\x1f", None),
            (b"BZh0", None),
            (b"BZ", None),
            // A failing zlib check value, and CINFO 8.
            (&[0x78, 0x9d], None),
            (&[0x88, 0x98], None),
            (b"plain text", None),
        ];
        for (data, expected) in cases {
            assert_eq!(Format::detect(data), *expected, "{data:02x?}");
        }
    }

    #[test]
    fn detection_reads_only_the_leading_bytes() {
        for &(format, magic) in MAGIC {
            assert!(magic.len() <= Format::DETECT_LEN);
            let mut data = magic.to_vec();
            data.extend_from_slice(b"trailing data");
            assert_eq!(Format::detect(&data), Some(format));
        }
    }
}
