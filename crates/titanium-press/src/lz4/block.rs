//! The data of a compressed LZ4 block: sequences of a literal run and a
//! match.
//!
//! [`Block::run`] decodes into an output slice whose prefix already holds
//! output of the same stream, like the DEFLATE decoder; older history comes
//! from a [`Window`]. Each length is checked as soon as it has been read,
//! before anything of the run or match is written. So what a block decodes
//! to before an error does not depend on how the input and output are split.

use super::FormatError;
use super::copy::{copy_match, copy_short};
use crate::deflate::{DecodeError, Status, Window};

/// The farthest that a match may reach.
pub(super) const MAX_DISTANCE: usize = 65_535;
/// The shortest match.
pub(super) const MIN_MATCH: usize = 4;
/// The largest literal length and match length code in a token. More bytes
/// of the length follow then.
pub(super) const MAX_CODE: usize = 15;

/// The input that the fast loop needs for a sequence: a token, 16 bytes of
/// literals, of which at most 14 count, and a distance.
const IN_MARGIN: usize = 1 + 16 + 2;
/// The output that the fast loop needs after a literal run or a match: what
/// a copy may write beyond its end.
const OVERRUN: usize = 32;
/// The output that the fast loop needs for a sequence.
const OUT_MARGIN: usize = 14 + MIN_MATCH + 14 + OVERRUN;

/// Where the decoder stands in a sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Token,
    /// Reading the rest of the literal length.
    LiteralLength,
    Literals,
    /// Before the first and the second byte of the distance.
    Distance,
    DistanceHigh,
    /// Reading the rest of the match length.
    MatchLength,
    Match,
}

/// The state in the data of a compressed block.
#[derive(Clone, Debug)]
pub(super) struct Block {
    step: Step,
    /// The stored bytes that have not been consumed.
    left: usize,
    /// The bytes that the block may still decode to.
    room: usize,
    /// The length of the literal run or match as far as it has been read,
    /// then the bytes of it that are not copied yet.
    len: usize,
    /// The match length code of the token.
    code: usize,
    distance: usize,
}

/// The output of a call: the slice that holds it, up to `at`.
struct Output<'a> {
    bytes: &'a mut [u8],
    at: usize,
    /// Where the output of the call starts.
    from: usize,
    /// The history that a match may reach at `from`.
    reach: usize,
}

impl Output<'_> {
    /// Whether a match may have this distance.
    fn reaches(&self, distance: usize) -> bool {
        distance <= self.reach + (self.at - self.from)
    }
}

impl Block {
    /// A block with `stored` bytes of data, which may decode to at most
    /// `room` bytes.
    pub(super) const fn new(stored: usize, room: usize) -> Self {
        Self {
            step: Step::Token,
            left: stored,
            room,
            len: 0,
            code: 0,
            distance: 0,
        }
    }

    /// Decodes from `input[*ip..]` until the block ends, and returns `None`,
    /// or until the input runs out or the output is full. `out[..*op]` is
    /// earlier output. `reach` is how much history a match may reach at
    /// `*op`; it grows with the output.
    pub(super) fn run(
        &mut self,
        input: &[u8],
        ip: &mut usize,
        out: &mut [u8],
        op: &mut usize,
        reach: &mut usize,
        window: &Window,
    ) -> Result<Option<Status>, DecodeError> {
        let there = self.left.min(input.len() - *ip);
        let data = &input[*ip..*ip + there];
        let last = there == self.left;
        let mut i = 0;
        let mut output = Output {
            bytes: out,
            at: *op,
            from: *op,
            reach: *reach,
        };
        let result = self.steps(data, &mut i, last, &mut output, window);
        let made = output.at - output.from;
        *op = output.at;
        *ip += i;
        *reach = (*reach + made).min(MAX_DISTANCE);
        self.left -= i;
        self.room -= made;
        result
    }

    /// [`Block::run`] on the data of the block that is there, which is the
    /// `last` of it or not.
    fn steps(
        &mut self,
        data: &[u8],
        i: &mut usize,
        last: bool,
        out: &mut Output<'_>,
        window: &Window,
    ) -> Result<Option<Status>, DecodeError> {
        // What to do without more data.
        let starved = if last {
            Err(FormatError::UnfinishedBlock.into())
        } else {
            Ok(Some(Status::NeedsInput))
        };
        loop {
            let room = self.room - (out.at - out.from);
            match self.step {
                Step::Token => {
                    self.fast(data, i, out, window);
                    if self.step != Step::Token {
                        continue;
                    }
                    let Some(&token) = data.get(*i) else {
                        return starved;
                    };
                    *i += 1;
                    self.len = usize::from(token >> 4);
                    self.code = usize::from(token & 15);
                    self.step = if self.len == MAX_CODE {
                        Step::LiteralLength
                    } else {
                        // The fast loop may have added output.
                        let room = self.room - (out.at - out.from);
                        self.check_literals(self.left - *i, room)?;
                        Step::Literals
                    };
                }
                Step::LiteralLength => {
                    if !self.read_length(data, i) {
                        return starved;
                    }
                    self.check_literals(self.left - *i, room)?;
                    self.step = Step::Literals;
                }
                Step::Literals => {
                    let free = out.bytes.len() - out.at;
                    let n = self.len.min(free).min(data.len() - *i);
                    out.bytes[out.at..out.at + n].copy_from_slice(&data[*i..*i + n]);
                    out.at += n;
                    *i += n;
                    self.len -= n;
                    if self.len > 0 {
                        return Ok(Some(if n == free {
                            Status::NeedsOutput
                        } else {
                            Status::NeedsInput
                        }));
                    }
                    if last && *i == data.len() {
                        return Ok(None);
                    }
                    self.step = Step::Distance;
                }
                Step::Distance => {
                    let Some(&low) = data.get(*i) else {
                        return starved;
                    };
                    *i += 1;
                    self.distance = low.into();
                    self.step = Step::DistanceHigh;
                }
                Step::DistanceHigh => {
                    let Some(&high) = data.get(*i) else {
                        return starved;
                    };
                    *i += 1;
                    self.distance |= usize::from(high) << 8;
                    if self.distance == 0 {
                        return Err(FormatError::ZeroDistance.into());
                    }
                    if !out.reaches(self.distance) {
                        return Err(DecodeError::DistanceTooFarBack);
                    }
                    self.len = MIN_MATCH + self.code;
                    self.step = if self.code == MAX_CODE {
                        Step::MatchLength
                    } else {
                        self.check_match(room)?;
                        Step::Match
                    };
                }
                Step::MatchLength => {
                    if !self.read_length(data, i) {
                        return starved;
                    }
                    self.check_match(room)?;
                    self.step = Step::Match;
                }
                Step::Match => {
                    let n = self.len.min(out.bytes.len() - out.at);
                    copy_any(out.bytes, out.at, self.distance, n, window);
                    out.at += n;
                    self.len -= n;
                    if self.len > 0 {
                        return Ok(Some(Status::NeedsOutput));
                    }
                    self.step = Step::Token;
                }
            }
        }
    }

    /// Reads on in the bytes that a length goes on with; false if there are
    /// not enough.
    fn read_length(&mut self, data: &[u8], i: &mut usize) -> bool {
        while let Some(&byte) = data.get(*i) {
            *i += 1;
            // The data is at most 4 MiB long, so this does not overflow.
            self.len += usize::from(byte);
            if byte != 255 {
                return true;
            }
        }
        false
    }

    /// Checks the length of a literal run against the stored bytes `left` in
    /// the block, and the `room` in it.
    fn check_literals(&self, left: usize, room: usize) -> Result<(), FormatError> {
        if self.len > left {
            return Err(FormatError::UnfinishedBlock);
        }
        if self.len > room {
            return Err(FormatError::BlockTooLarge);
        }
        Ok(())
    }

    /// Checks the length of a match against the `room` in the block.
    fn check_match(&self, room: usize) -> Result<(), FormatError> {
        if self.len > room {
            return Err(FormatError::BlockTooLarge);
        }
        Ok(())
    }

    /// Decodes whole sequences while the margins allow. Leaves everything
    /// else, errors included, to [`Block::steps`].
    #[inline(never)]
    fn fast(&mut self, data: &[u8], ip: &mut usize, out: &mut Output<'_>, window: &Window) {
        let end = out.bytes.len().min(out.from + self.room);
        let (mut i, mut o) = (*ip, out.at);
        // The first position that a match may reach, unless there is more
        // history in the window.
        let start = out.from.saturating_sub(out.reach);
        let bytes = &mut out.bytes[..end];
        'sequences: while let Some(head) = data.get(i..i + IN_MARGIN)
            && end - o >= OUT_MARGIN
        {
            let token = usize::from(head[0]);
            let (literals, code) = (token >> 4, token & MAX_CODE);
            let distance;
            if literals < MAX_CODE {
                bytes[o..o + 16].copy_from_slice(&head[1..17]);
                o += literals;
                distance = u16::from_le_bytes([head[literals + 1], head[literals + 2]]);
                i += literals + 3;
            } else {
                let mut at = i + 1;
                let mut literals = MAX_CODE;
                loop {
                    let Some(&byte) = data.get(at) else {
                        break 'sequences;
                    };
                    at += 1;
                    literals += usize::from(byte);
                    if byte != 255 {
                        break;
                    }
                }
                if data.len() - at < literals + 2 || end - o < literals + OUT_MARGIN {
                    break;
                }
                bytes[o..o + literals].copy_from_slice(&data[at..at + literals]);
                o += literals;
                i = at + literals + 2;
                distance = u16::from_le_bytes([data[i - 2], data[i - 1]]);
            }
            let distance = usize::from(distance);
            // Also for the distance 0.
            if distance.wrapping_sub(1) >= o - start {
                if distance > o
                    && distance <= out.reach + (o - out.from)
                    && code < MAX_CODE
                    && let Some(chunk) = window.cells_back(distance - o).first_chunk::<18>()
                    && distance - o >= 18
                {
                    // The whole match is in the window.
                    bytes[o..o + 18].copy_from_slice(chunk);
                    o += MIN_MATCH + code;
                    continue;
                }
                i -= 2;
                self.code = code;
                self.step = Step::Distance;
                break;
            }
            let mut len = MIN_MATCH + code;
            if code < MAX_CODE {
                copy_short(bytes, o, distance, len);
            } else {
                self.step = Step::MatchLength;
                self.distance = distance;
                self.len = len;
                if !self.read_length(data, &mut i) {
                    break;
                }
                len = self.len;
                if end - o < len + OVERRUN {
                    // The slow path checks the length, which it adds
                    // nothing to.
                    i -= 1;
                    self.len -= usize::from(data[i]);
                    break;
                }
                self.step = Step::Token;
                copy_match(bytes, o, distance, len);
            }
            o += len;
        }
        *ip = i;
        out.at = o;
    }
}

/// Copies `len` bytes of a match to `out[op..]`, from the window as far as
/// it starts before `out`.
fn copy_any(out: &mut [u8], op: usize, distance: usize, len: usize, window: &Window) {
    let mut done = 0;
    if distance > op {
        let back = distance - op;
        done = back.min(len);
        window.copy_back(back, &mut out[op..op + done]);
    }
    if done < len {
        super::copy::copy_exact(out, op + done, distance, len - done);
    }
}
