//! The streaming gzip header parser.

use alloc::vec::Vec;

use super::Header;
use super::decode::GzipOptions;
use crate::checksum::Crc32;
use crate::deflate::DecodeError;

const FTEXT: u8 = 0x01;
const FHCRC: u8 = 0x02;
const FEXTRA: u8 = 0x04;
const FNAME: u8 = 0x08;
const FCOMMENT: u8 = 0x10;
const RESERVED: u8 = 0xe0;

/// The part of the header being read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    /// The ten fixed bytes.
    Fixed,
    /// The two bytes of the extra field length.
    ExtraLength,
    /// The extra field, of this length.
    Extra(usize),
    Name,
    Comment,
    /// The two bytes of the header CRC.
    Crc,
    Done,
}

/// Reads a gzip member header from input in pieces of any size.
///
/// Every header byte before the header CRC goes through one CRC-32 with
/// its full 32-bit state: the low 16 bits of an unfinished CRC do not
/// determine those of the finished one.
#[derive(Clone, Debug)]
pub(super) struct HeaderParser {
    part: Part,
    /// The fixed bytes, or the extra length and CRC bytes, read so far.
    bytes: [u8; 10],
    have: usize,
    flags: u8,
    crc: Crc32,
    header: Header,
    /// The field being read.
    field: Vec<u8>,
    /// Whether a member precedes this one: then bytes that are not a gzip
    /// header are trailing data.
    later: bool,
}

impl HeaderParser {
    pub(super) fn new(later: bool) -> Self {
        Self {
            part: Part::Fixed,
            bytes: [0; 10],
            have: 0,
            flags: 0,
            crc: Crc32::new(),
            header: Header::default(),
            field: Vec::new(),
            later,
        }
    }

    /// The parsed header, once [`HeaderParser::feed`] reported it done.
    pub(super) fn take_header(&mut self) -> Header {
        core::mem::take(&mut self.header)
    }

    /// Reads into `bytes` until it holds `n` bytes, feeding the CRC.
    fn fill(&mut self, n: usize, input: &[u8], ip: &mut usize) -> bool {
        let take = (n - self.have).min(input.len() - *ip);
        let chunk = &input[*ip..*ip + take];
        self.bytes[self.have..self.have + take].copy_from_slice(chunk);
        if self.part != Part::Crc {
            self.crc.update(chunk);
        }
        self.have += take;
        *ip += take;
        self.have == n
    }

    /// Reads a zero-terminated field of at most `max` bytes; returns it
    /// once complete.
    fn text(
        &mut self,
        max: usize,
        input: &[u8],
        ip: &mut usize,
    ) -> Result<Option<Vec<u8>>, DecodeError> {
        let rest = &input[*ip..];
        let (body, done) = match rest.iter().position(|&b| b == 0) {
            Some(end) => (&rest[..end], true),
            None => (rest, false),
        };
        if self.field.len() + body.len() > max {
            return Err(DecodeError::HeaderFieldTooLong);
        }
        self.field.extend_from_slice(body);
        let used = body.len() + usize::from(done);
        self.crc.update(&rest[..used]);
        *ip += used;
        Ok(done.then(|| core::mem::take(&mut self.field)))
    }

    /// Reads header bytes from `input`; returns whether the header is
    /// complete. Stops right after the header.
    pub(super) fn feed(
        &mut self,
        input: &[u8],
        ip: &mut usize,
        limits: &GzipOptions,
    ) -> Result<bool, DecodeError> {
        loop {
            match self.part {
                Part::Fixed => {
                    // Check the magic bytes as soon as they arrive.
                    let start = self.have;
                    let done = self.fill(10, input, ip);
                    let magic = [0x1f, 0x8b];
                    for k in start..self.have.min(2) {
                        if self.bytes[k] != magic[k] {
                            return Err(if self.later {
                                DecodeError::TrailingData
                            } else {
                                DecodeError::NotGzip
                            });
                        }
                    }
                    if !done {
                        return Ok(false);
                    }
                    let b = self.bytes;
                    if b[2] != 8 {
                        return Err(DecodeError::UnsupportedMethod);
                    }
                    self.flags = b[3];
                    if self.flags & RESERVED != 0 {
                        return Err(DecodeError::ReservedFlags);
                    }
                    self.header.mtime = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
                    self.header.xfl = b[8];
                    self.header.os = b[9];
                    self.header.text = self.flags & FTEXT != 0;
                    self.header.header_crc = self.flags & FHCRC != 0;
                    self.have = 0;
                    self.part = Part::ExtraLength;
                }
                Part::ExtraLength => {
                    if self.flags & FEXTRA == 0 {
                        self.part = Part::Name;
                        continue;
                    }
                    if !self.fill(2, input, ip) {
                        return Ok(false);
                    }
                    let len = usize::from(u16::from_le_bytes([self.bytes[0], self.bytes[1]]));
                    if len > limits.max_extra {
                        return Err(DecodeError::HeaderFieldTooLong);
                    }
                    self.have = 0;
                    self.part = Part::Extra(len);
                }
                Part::Extra(len) => {
                    let take = (len - self.field.len()).min(input.len() - *ip);
                    let chunk = &input[*ip..*ip + take];
                    self.field.extend_from_slice(chunk);
                    self.crc.update(chunk);
                    *ip += take;
                    if self.field.len() < len {
                        return Ok(false);
                    }
                    self.header.extra = Some(core::mem::take(&mut self.field));
                    self.part = Part::Name;
                }
                Part::Name => {
                    if self.flags & FNAME != 0 {
                        let Some(name) = self.text(limits.max_name, input, ip)? else {
                            return Ok(false);
                        };
                        self.header.name = Some(name);
                    }
                    self.part = Part::Comment;
                }
                Part::Comment => {
                    if self.flags & FCOMMENT != 0 {
                        let Some(comment) = self.text(limits.max_comment, input, ip)? else {
                            return Ok(false);
                        };
                        self.header.comment = Some(comment);
                    }
                    self.part = Part::Crc;
                }
                Part::Crc => {
                    if self.flags & FHCRC != 0 {
                        if !self.fill(2, input, ip) {
                            return Ok(false);
                        }
                        let expected = u16::from_le_bytes([self.bytes[0], self.bytes[1]]);
                        let actual = self.crc.value() as u16;
                        if expected != actual {
                            return Err(DecodeError::HeaderChecksumMismatch { expected, actual });
                        }
                    }
                    self.part = Part::Done;
                }
                Part::Done => return Ok(true),
            }
        }
    }
}
