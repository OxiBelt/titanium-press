//! The codes of literal lengths, match lengths and offsets (RFC 8878
//! section 3.1.1.3.2.1) and their predefined distributions (section
//! 3.1.1.3.2.2), shared by the decoder and the encoder.

/// The largest accuracy log of the literal length and match length codes.
pub(super) const LENGTHS_LOG_MAX: u32 = 9;
/// The largest accuracy log of the offset codes.
pub(super) const OFFSETS_LOG_MAX: u32 = 8;

/// The number of literal length codes.
pub(super) const LL_CODES: usize = 36;
/// The number of match length codes.
pub(super) const ML_CODES: usize = 53;
/// The number of offset codes: an offset value has at most 32 bits.
pub(super) const OF_CODES: usize = 32;

/// The least match length.
pub(super) const MIN_MATCH: u32 = 3;

/// The literal length of each code, before its extra bits are added.
pub(super) const LL_BASE: [u32; LL_CODES] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28, 32, 40, 48, 64,
    128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536,
];
/// The number of extra bits of each literal length code.
pub(super) const LL_BITS: [u8; LL_CODES] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11,
    12, 13, 14, 15, 16,
];

/// The match length of each code, before its extra bits are added.
pub(super) const ML_BASE: [u32; ML_CODES] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27,
    28, 29, 30, 31, 32, 33, 34, 35, 37, 39, 41, 43, 47, 51, 59, 67, 83, 99, 131, 259, 515, 1027,
    2051, 4099, 8195, 16387, 32771, 65539,
];
/// The number of extra bits of each match length code.
pub(super) const ML_BITS: [u8; ML_CODES] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
];

/// The accuracy log of [`LL_DEFAULT`].
pub(super) const LL_DEFAULT_LOG: u32 = 6;
/// The predefined distribution of the literal length codes; -1 is a
/// probability of less than 1.
pub(super) const LL_DEFAULT: [i16; LL_CODES] = [
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1,
    -1, -1, -1, -1,
];
/// The accuracy log of [`ML_DEFAULT`].
pub(super) const ML_DEFAULT_LOG: u32 = 6;
/// The predefined distribution of the match length codes.
pub(super) const ML_DEFAULT: [i16; ML_CODES] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];
/// The accuracy log of [`OF_DEFAULT`].
pub(super) const OF_DEFAULT_LOG: u32 = 5;
/// The predefined distribution of the offset codes, which has none above
/// 28.
pub(super) const OF_DEFAULT: [i16; 29] = [
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Every length has exactly one code.
    fn check_codes(base: &[u32], bits: &[u8], last: u32) {
        for i in 1..base.len() {
            assert_eq!(base[i - 1] + (1 << bits[i - 1]), base[i], "{i}");
        }
        let end = base.len() - 1;
        assert_eq!(base[end] + (1 << bits[end]) - 1, last);
    }

    #[test]
    fn codes_cover_every_length_once() {
        check_codes(&LL_BASE, &LL_BITS, 131_071);
        check_codes(&ML_BASE, &ML_BITS, 131_074);
        assert_eq!(ML_BASE[0], MIN_MATCH);
    }

    #[test]
    fn default_distributions_add_up() {
        let cells =
            |counts: &[i16]| -> u32 { counts.iter().map(|&n| u32::from(n.unsigned_abs())).sum() };
        assert_eq!(cells(&LL_DEFAULT), 1 << LL_DEFAULT_LOG);
        assert_eq!(cells(&ML_DEFAULT), 1 << ML_DEFAULT_LOG);
        assert_eq!(cells(&OF_DEFAULT), 1 << OF_DEFAULT_LOG);
    }
}
