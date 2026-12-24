//! The CRC-32 of bzip2: the polynomial of [`Crc32`], but with the most
//! significant bit of each byte first.
//!
//! So it is the CRC-32 of the bytes with their bits reversed, itself with
//! its bits reversed, and the kernels of that one can be used.

use crate::checksum::Crc32;

/// The bytes whose bits are reversed at a time.
const BUFFER: usize = 1024;

/// An incremental CRC-32 of bzip2.
///
/// It gathers its input in a buffer, so that many short pieces cost little
/// more than a long one.
#[derive(Clone)]
pub(super) struct Crc {
    crc: Crc32,
    /// The last bytes, with their bits reversed; the first `len` count.
    buffer: [u8; BUFFER],
    len: usize,
}

impl Crc {
    pub(super) const fn new() -> Self {
        Self {
            crc: Crc32::new(),
            buffer: [0; BUFFER],
            len: 0,
        }
    }

    /// Feeds `data`.
    pub(super) fn update(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            let room = &mut self.buffer[self.len..];
            let (now, later) = data.split_at(data.len().min(room.len()));
            for (reversed, byte) in room.iter_mut().zip(now) {
                *reversed = byte.reverse_bits();
            }
            self.len += now.len();
            if self.len == BUFFER {
                self.crc.update(&self.buffer);
                self.len = 0;
            }
            data = later;
        }
    }

    /// Feeds `count` times the same byte.
    pub(super) fn fill(&mut self, byte: u8, mut count: usize) {
        while count > 0 {
            let end = BUFFER.min(self.len + count);
            self.buffer[self.len..end].fill(byte.reverse_bits());
            count -= end - self.len;
            self.len = end % BUFFER;
            if end == BUFFER {
                self.crc.update(&self.buffer);
            }
        }
    }

    /// The CRC of the bytes fed so far.
    pub(super) fn value(&self) -> u32 {
        let mut crc = self.crc;
        crc.update(&self.buffer[..self.len]);
        crc.value().reverse_bits()
    }

    /// The CRC-32 of `data` in one call.
    pub(super) fn checksum(data: &[u8]) -> u32 {
        let mut crc = Self::new();
        crc.update(data);
        crc.value()
    }
}

/// The checksum of a stream, `stream`, after another block with the
/// checksum `block`.
pub(super) const fn combine(stream: u32, block: u32) -> u32 {
    stream.rotate_left(1) ^ block
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The definition: one bit after the other.
    fn bitwise(data: &[u8]) -> u32 {
        !data.iter().fold(!0u32, |crc, &byte| {
            (0..8).fold(crc ^ u32::from(byte) << 24, |crc, _| {
                (crc << 1) ^ (0x04c1_1db7 & (crc >> 31).wrapping_neg())
            })
        })
    }

    #[test]
    fn matches_the_definition() {
        assert_eq!(Crc::checksum(b"123456789"), 0xfc89_1918);
        assert_eq!(Crc::checksum(b""), 0);
        let data: Vec<u8> = (0..5000u32).map(|i| ((i * i) >> 5) as u8).collect();
        for len in [1, 7, 31, 32, 1023, 1024, 1025, 5000] {
            assert_eq!(Crc::checksum(&data[..len]), bitwise(&data[..len]), "{len}");
        }
    }

    #[test]
    fn pieces_and_fills_give_the_same() {
        let mut data = Vec::new();
        let mut crc = Crc::new();
        let lengths = [3, 0, 1000, 21, 1, 1024, 2048, 700, 5];
        for (i, len) in lengths.into_iter().enumerate() {
            let byte = 0x25 ^ i as u8;
            if i % 2 == 0 {
                data.resize(data.len() + len, byte);
                crc.fill(byte, len);
            } else {
                let piece: Vec<u8> = (0..len).map(|k| k as u8 ^ byte).collect();
                data.extend_from_slice(&piece);
                crc.update(&piece);
            }
            assert_eq!(crc.value(), bitwise(&data), "{i}");
        }
    }
}
