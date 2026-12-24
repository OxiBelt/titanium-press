use alloc::vec::Vec;

use super::{Bcj, Chain, Filter, Pieces};
use crate::checksum::Crc32;

struct Rng(u32);

impl Rng {
    fn below(&mut self, end: usize) -> usize {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 8) as usize % end
    }
}

/// Bytes in which every converter finds much to convert.
fn code(len: usize) -> Vec<u8> {
    let common = [
        0x00, 0xff, 0x01, 0xe8, 0xe9, 0x48, 0x4b, 0xeb, 0xf0, 0xf8, 0x40, 0x7f, 0xc0, 0x94, 0x90,
        0x17, 0x97, 0x31, 0x71, 0xef, 0x13, 0x10, 0x16, 0x05,
    ];
    let mut rng = Rng(1);
    let mut byte = || match rng.below(4) {
        0 => rng.below(256) as u8,
        _ => common[rng.below(common.len())],
    };
    (0..len).map(|_| byte()).collect()
}

/// A start offset that wraps around in the middle of the code.
const START: u32 = 0u32.wrapping_sub(0x8000);

/// The CRC-32 of [`code`] as liblzma 5.8.5 decodes it with each filter, from
/// the start offsets 0 and [`START`].
#[test]
fn converters_agree_with_liblzma() {
    let code = code((1 << 16) + 3);
    assert_eq!(Crc32::checksum(&code), 0x3955_cd45);
    for (bcj, expected) in [
        (Bcj::X86, [0x29d2_1b8d, 0x5095_d85d]),
        (Bcj::PowerPc, [0xcccd_347d, 0x5b87_7120]),
        (Bcj::Ia64, [0x695c_ceb6, 0x92d2_9dd6]),
        (Bcj::Arm, [0x0f3c_d137, 0x729e_fabd]),
        (Bcj::ArmThumb, [0xae48_aef2, 0x8ba0_e1ed]),
        (Bcj::Sparc, [0x963d_e9ac, 0x0b29_90ec]),
        (Bcj::Arm64, [0x6885_4de0, 0x8b9d_a2b2]),
        (Bcj::RiscV, [0x78e4_96b2, 0x3a56_d7af]),
    ] {
        for (start, expected) in [0, START].into_iter().zip(expected) {
            let mut data = code.clone();
            Filter::bcj(bcj, start).undo(&mut data);
            assert_eq!(Crc32::checksum(&data), expected, "{bcj:?} {start:#x}");
        }
    }
}

#[test]
fn delta_adds_the_byte_at_its_distance() {
    for distance in [1, 2, 3, 7, 255, 256] {
        let differences: Vec<u8> = (0..1000u32).map(|i| (i * 7 / 3) as u8).collect();
        let mut data = differences.clone();
        let mut filter = Filter::delta((distance - 1) as u8);
        // In two pieces, so that the history is needed.
        let (first, second) = data.split_at_mut(300);
        assert_eq!(filter.undo(first), 300);
        assert_eq!(filter.undo(second), 700);
        for (i, difference) in differences.iter().enumerate() {
            let earlier = i.checked_sub(distance).map_or(0, |from| data[from]);
            assert_eq!(data[i], difference.wrapping_add(earlier));
        }
    }
}

#[test]
fn pieces_of_any_size_give_the_same() {
    use Bcj::{Arm, Arm64, ArmThumb, Ia64, PowerPc, RiscV, Sparc, X86};
    let code = code(5000);
    let mut rng = Rng(7);
    for bcj in [X86, PowerPc, Ia64, Arm, ArmThumb, Sparc, Arm64, RiscV] {
        for others in [&[][..], &[X86], &[Ia64, X86]] {
            for len in (0..40).chain([4999, 5000]) {
                let mut chain = Chain::default();
                for other in others {
                    chain.push(Filter::bcj(*other, 0x100));
                }
                chain.push(Filter::bcj(bcj, 0x40));
                let mut pieces = Pieces::new(chain.clone());
                let mut whole = code[..len].to_vec();
                chain.undo(&mut whole);
                let mut out = Vec::new();
                let mut rest = &code[..len];
                while !rest.is_empty() {
                    let most = [1, 7, 700][rng.below(3)];
                    let (piece, after) = rest.split_at(rng.below(most + 1).min(rest.len()));
                    rest = after;
                    pieces.push(piece, false);
                    // Taken in two parts, or not at once.
                    let ready = pieces.ready().len();
                    let count = [ready, ready / 2, 0][rng.below(3)];
                    out.extend_from_slice(&pieces.ready()[..count]);
                    pieces.take(count);
                }
                // A filter looks at most 16 bytes ahead.
                assert!(pieces.bytes.len() - pieces.ready().len() < 16 * (1 + others.len()));
                pieces.push(&[], true);
                assert_eq!(pieces.ready().len(), pieces.bytes.len());
                out.extend_from_slice(pieces.ready());
                assert!(out == whole, "{others:?} {bcj:?} {len}");
            }
        }
    }
}
