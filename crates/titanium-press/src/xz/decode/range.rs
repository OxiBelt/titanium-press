//! The range decoder of LZMA and its adaptive bit models.

use core::hint::select_unpredictable as select;

/// The probability that the next bit is 0, in units of 1 / 2048.
pub(super) type Model = u16;

/// Where every model starts: both bits are equally likely.
pub(super) const EVEN: Model = 1 << 10;

/// Below this the range takes in the next byte.
const TOP: u32 = 1 << 24;

/// The state of the range decoder, kept between calls.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct RangeState {
    range: u32,
    code: u32,
    /// The input bytes read.
    at: usize,
}

/// The range decoder at work on the data of a chunk.
///
/// It reads zeros after the end of the data, so that no bit is an error.
/// [`overrun`](Self::overrun) tells afterwards, before the caller believes
/// what it decoded.
pub(super) struct RangeDecoder<'a> {
    range: u32,
    code: u32,
    at: usize,
    input: &'a [u8],
}

impl RangeState {
    /// The state at the start of `input`: a zero byte and the first four
    /// bytes of the code.
    pub(super) fn start(input: &[u8]) -> Option<Self> {
        let [0, code @ ..] = *input.first_chunk::<5>()? else {
            return None;
        };
        Some(Self {
            range: u32::MAX,
            code: u32::from_be_bytes(code),
            at: 5,
        })
    }
}

impl<'a> RangeDecoder<'a> {
    #[inline(always)]
    pub(super) fn resume(from: RangeState, input: &'a [u8]) -> Self {
        let RangeState { range, code, at } = from;
        Self {
            range,
            code,
            at,
            input,
        }
    }

    #[inline(always)]
    pub(super) fn state(&self) -> RangeState {
        RangeState {
            range: self.range,
            code: self.code,
            at: self.at,
        }
    }

    /// Whether the decoder has read past the end of the input.
    #[inline(always)]
    pub(super) fn overrun(&self) -> bool {
        self.at > self.input.len()
    }

    /// Whether the data ends here: with a code of zero, after the last
    /// normalization, which may read one more byte.
    pub(super) fn finished(&mut self) -> bool {
        self.normalize();
        self.code == 0 && self.at == self.input.len()
    }

    #[inline(always)]
    fn normalize(&mut self) {
        if self.range < TOP {
            let byte = self.input.get(self.at).copied().unwrap_or(0);
            self.range <<= 8;
            self.code = self.code << 8 | u32::from(byte);
            self.at += 1;
        }
    }

    /// Decodes a bit that decides what comes next, so the caller branches
    /// on it anyway.
    #[inline(always)]
    pub(super) fn bit(&mut self, model: &mut Model) -> bool {
        self.normalize();
        let p = u32::from(*model);
        let bound = (self.range >> 11) * p;
        if self.code < bound {
            self.range = bound;
            *model = (p + ((2048 - p) >> 5)) as Model;
            false
        } else {
            self.range -= bound;
            self.code -= bound;
            *model = (p - (p >> 5)) as Model;
            true
        }
    }

    /// Decodes a bit of a number. A processor could not predict it well,
    /// so this selects instead of branching.
    #[inline(always)]
    pub(super) fn digit(&mut self, model: &mut Model) -> usize {
        self.normalize();
        let p = u32::from(*model);
        let bound = (self.range >> 11) * p;
        let zero = self.code < bound;
        self.range = select(zero, bound, self.range.wrapping_sub(bound));
        self.code = select(zero, self.code, self.code.wrapping_sub(bound));
        // `p + ((2048 - p) >> 5)` for a zero, `p - (p >> 5)` for a one. The
        // first shift rounds down, hence the 31, and what it leaves in the
        // high half of a negative number is cut off.
        let step = select(zero, p.wrapping_sub(2048 - 31), p) >> 5;
        *model = p.wrapping_sub(step) as Model;
        usize::from(!zero)
    }

    /// Decodes a number of `log2(N)` bits, highest first, each with a
    /// model that depends on the bits before it. The result has a leading
    /// 1 in front of them.
    #[inline(always)]
    pub(super) fn tree<const N: usize>(&mut self, models: &mut [Model; N]) -> usize {
        const { assert!(N.is_power_of_two()) };
        let mut number = 1;
        let mut model = models[1 & (N - 1)];
        for _ in 0..N.ilog2() {
            // Both models that may be next are loaded before it is known
            // which one it is, so the next bit does not wait for memory.
            let at = 2 * number;
            let next = [models[at & (N - 1)], models[(at + 1) & (N - 1)]];
            let bit = self.digit(&mut model);
            models[number & (N - 1)] = model;
            number = at + bit;
            model = select(bit == 0, next[0], next[1]);
        }
        number
    }

    /// Decodes a number of `count` bits, lowest first, each with a model
    /// that depends on the bits before it: those from `first` + 1 on.
    #[inline(always)]
    pub(super) fn reverse_tree<const N: usize>(
        &mut self,
        models: &mut [Model; N],
        first: usize,
        count: u32,
    ) -> u32 {
        const { assert!(N.is_power_of_two()) };
        let mut number = 1;
        let mut value = 0;
        let mut model = models[(first + 1) & (N - 1)];
        for shift in 0..count {
            let at = first + 2 * number;
            let next = [models[at & (N - 1)], models[(at + 1) & (N - 1)]];
            let bit = self.digit(&mut model);
            models[(first + number) & (N - 1)] = model;
            number = 2 * number + bit;
            value |= (bit as u32) << shift;
            model = select(bit == 0, next[0], next[1]);
        }
        value
    }

    /// Decodes `count` bits without models, highest first, behind those of
    /// `number`.
    #[inline(always)]
    pub(super) fn direct(&mut self, number: u32, count: u32) -> u32 {
        let mut number = number;
        for _ in 0..count {
            self.normalize();
            self.range >>= 1;
            self.code = self.code.wrapping_sub(self.range);
            // All ones for a zero bit, whose code was below the range.
            let zero = (self.code as i32 >> 31) as u32;
            self.code = self.code.wrapping_add(self.range & zero);
            number = (number << 1).wrapping_add(zero.wrapping_add(1));
        }
        number
    }
}
