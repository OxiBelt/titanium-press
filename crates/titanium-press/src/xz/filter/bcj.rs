//! The branch converters (BCJ) for machine code.
//!
//! The encoder turns the relative targets of calls and jumps into absolute
//! ones, which repeat more often. Here they become relative again. Which
//! bytes hold such a target is a guess that the encoder and the decoder
//! make in the same way.

/// The architectures with a branch converter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::xz) enum Bcj {
    X86,
    PowerPc,
    Ia64,
    Arm,
    ArmThumb,
    Sparc,
    Arm64,
    RiscV,
}

impl Bcj {
    /// The converter with this filter ID.
    pub(in crate::xz) fn from_id(id: u64) -> Option<Self> {
        Some(match id {
            0x04 => Self::X86,
            0x05 => Self::PowerPc,
            0x06 => Self::Ia64,
            0x07 => Self::Arm,
            0x08 => Self::ArmThumb,
            0x09 => Self::Sparc,
            0x0a => Self::Arm64,
            0x0b => Self::RiscV,
            _ => return None,
        })
    }

    /// What the start offset must be a multiple of.
    pub(in crate::xz) fn alignment(self) -> u32 {
        match self {
            Self::X86 => 1,
            Self::ArmThumb | Self::RiscV => 2,
            Self::PowerPc | Self::Arm | Self::Sparc | Self::Arm64 => 4,
            Self::Ia64 => 16,
        }
    }

    /// Converts `data`, whose first byte is at `position`, and returns how
    /// many bytes are done. `mask` is the state of the x86 converter.
    pub(super) fn undo(self, data: &mut [u8], position: u32, mask: &mut u32) -> usize {
        match self {
            Self::X86 => x86(data, position, mask),
            Self::PowerPc => words(data, position, power_pc),
            Self::Ia64 => ia64(data, position),
            Self::Arm => words(data, position, arm),
            Self::ArmThumb => arm_thumb(data, position),
            Self::Sparc => words(data, position, sparc),
            Self::Arm64 => words(data, position, arm64),
            Self::RiscV => risc_v(data, position),
        }
    }
}

/// Converts instructions of four bytes each.
#[inline(always)]
fn words(data: &mut [u8], position: u32, convert: impl Fn([u8; 4], u32) -> [u8; 4]) -> usize {
    let words = data.as_chunks_mut().0;
    let mut at = position;
    for word in words.iter_mut() {
        *word = convert(*word, at);
        at = at.wrapping_add(4);
    }
    words.len() * 4
}

/// `bl`: a 24-bit distance in words, counted from the instruction.
fn power_pc(word: [u8; 4], at: u32) -> [u8; 4] {
    const TARGET: u32 = 0x03ff_fffc;
    let code = u32::from_be_bytes(word);
    if code & !TARGET != 0x4800_0001 {
        return word;
    }
    let distance = (code & TARGET).wrapping_sub(at);
    (code & !TARGET | distance & TARGET).to_be_bytes()
}

/// `bl`: a 24-bit distance in words, counted from the instruction after
/// the next one.
fn arm([w0, w1, w2, op]: [u8; 4], at: u32) -> [u8; 4] {
    if op != 0xeb {
        return [w0, w1, w2, op];
    }
    let target = u32::from_le_bytes([w0, w1, w2, 0]) << 2;
    let [w0, w1, w2, _] = (target.wrapping_sub(at.wrapping_add(8)) >> 2).to_le_bytes();
    [w0, w1, w2, op]
}

/// `call`: a 30-bit distance in words, converted if it fits into 23 bits.
fn sparc(word: [u8; 4], at: u32) -> [u8; 4] {
    let code = u32::from_be_bytes(word);
    if !matches!(code >> 22, 0x100 | 0x1ff) {
        return word;
    }
    let distance = (code << 2).wrapping_sub(at) >> 2;
    let sign = 0u32.wrapping_sub(distance >> 22 & 1) << 22 & 0x3fff_ffff;
    (0x4000_0000 | sign | distance & 0x003f_ffff).to_be_bytes()
}

/// `bl`: a 26-bit distance in words. `adrp`: a 21-bit distance in pages of
/// 4 KiB, converted if it fits into 18 bits.
fn arm64(word: [u8; 4], at: u32) -> [u8; 4] {
    let code = u32::from_le_bytes(word);
    let converted = if code >> 26 == 0x25 {
        0x9400_0000 | code.wrapping_sub(at >> 2) & 0x03ff_ffff
    } else if code & 0x9f00_0000 == 0x9000_0000 {
        let target = code >> 29 & 3 | code >> 3 & 0x001f_fffc;
        if target.wrapping_add(0x0002_0000) & 0x001c_0000 != 0 {
            return word;
        }
        let distance = target.wrapping_sub(at >> 12);
        let sign = 0u32.wrapping_sub(distance & 0x0002_0000) & 0x00e0_0000;
        code & 0x9000_001f | (distance & 3) << 29 | (distance & 0x0003_fffc) << 3 | sign
    } else {
        return word;
    };
    converted.to_le_bytes()
}

/// `bl` as a pair of half words: a 22-bit distance in half words, counted
/// from the instruction after the next one.
fn arm_thumb(data: &mut [u8], position: u32) -> usize {
    let mut done = 0;
    while let Some(pair) = data[done..].first_chunk_mut::<4>() {
        let [b0, b1, b2, b3] = pair.map(u32::from);
        if b1 & 0xf8 != 0xf0 || b3 & 0xf8 != 0xf8 {
            done += 2;
            continue;
        }
        let target = (b1 & 7) << 19 | b0 << 11 | (b3 & 7) << 8 | b2;
        let at = position.wrapping_add(done as u32).wrapping_add(4);
        let distance = (target << 1).wrapping_sub(at) >> 1;
        *pair = [
            (distance >> 11) as u8,
            0xf0 | (distance >> 19) as u8 & 7,
            distance as u8,
            0xf8 | (distance >> 8) as u8 & 7,
        ];
        done += 4;
    }
    done
}

/// Bundles of 16 bytes: a template of 5 bits, which says what kind of unit
/// runs each of the three instructions of 41 bits, then these. `br.call`
/// has a 21-bit distance in bundles.
fn ia64(data: &mut [u8], position: u32) -> usize {
    /// For the template values 16 to 31, which of the three instructions
    /// are for a branch unit, a bit each.
    const BRANCHES: [u8; 16] = [4, 4, 6, 6, 0, 0, 7, 7, 4, 4, 0, 0, 4, 4, 0, 0];
    let bundles = data.as_chunks_mut().0;
    let mut at = position;
    for bytes in bundles.iter_mut() {
        let mut bundle = u128::from_le_bytes(*bytes);
        let template = (bundle & 0x1f) as usize;
        let branches = template.checked_sub(16).map_or(0, |i| BRANCHES[i]);
        for slot in 0..3 {
            let shift = 5 + 41 * slot;
            let code = bundle >> shift;
            if branches >> slot & 1 == 0 || code >> 37 & 0xf != 5 || code >> 9 & 7 != 0 {
                continue;
            }
            // The distance: bits 13 to 32, and bit 36 as the highest.
            let target = (code >> 13 & 0xf_ffff | (code >> 36 & 1) << 20) as u32;
            let distance = u128::from((target << 4).wrapping_sub(at) >> 4);
            bundle &= !((0xf_ffff << 13 | 1 << 36) << shift);
            bundle |= ((distance & 0xf_ffff) << 13 | (distance >> 20 & 1) << 36) << shift;
        }
        *bytes = bundle.to_le_bytes();
        at = at.wrapping_add(16);
    }
    bundles.len() * 16
}

/// `call` and `jmp`: an opcode byte, 0xe8 or 0xe9, and a 32-bit distance,
/// counted from the next instruction and converted if it fits into 25 bits.
///
/// Instructions start anywhere, so any byte may look like an opcode. `state`
/// has a bit for each of the last three bytes that did but were not
/// converted, the earliest lowest: the high byte of what would have been
/// the distance after such a byte must not change its class (0 or 0xff
/// against the rest), or the encoder and decoder would disagree.
fn x86(data: &mut [u8], position: u32, state: &mut u32) -> usize {
    let is_sign = |byte: u8| byte == 0 || byte == 0xff;
    let after = |mask: u32, bytes: usize| if bytes > 3 { 0 } else { mask >> bytes };
    let mut mask = *state;
    // The byte that `mask` belongs to.
    let mut last = 0;
    let mut done = 0;
    let end = data.len().saturating_sub(4);
    while done < end {
        if data[done] & 0xfe != 0xe8 {
            done += 1;
            continue;
        }
        mask = after(mask, done - last);
        last = done;
        let Some(field) = data[done + 1..].first_chunk_mut::<4>() else {
            break;
        };
        // The byte that must keep its class, if any.
        let guarded = (mask >> 1) as usize;
        let convertible = is_sign(field[3])
            && (mask == 0 || matches!(mask, 1 | 2 | 4) && !is_sign(field[guarded]));
        if !convertible {
            mask |= 8;
            done += 1;
            continue;
        }
        let at = position.wrapping_add(done as u32).wrapping_add(5);
        let mut distance = u32::from_le_bytes(*field).wrapping_sub(at);
        if mask != 0 {
            let shift = 8 * guarded as u32;
            if is_sign((distance >> shift) as u8) {
                distance = (distance ^ ((0x100 << shift) - 1)).wrapping_sub(at);
            }
        }
        distance &= 0x01ff_ffff;
        distance |= 0u32.wrapping_sub(distance & 0x0100_0000);
        *field = distance.to_le_bytes();
        done += 5;
    }
    *state = after(mask, done - last);
    done
}

/// `jal` with a 20-bit distance in half words, and pairs of `auipc` with an
/// instruction that adds the low 12 bits of a 32-bit distance.
///
/// The encoder writes a converted pair as an `auipc` to the register x2 and
/// the target in big-endian order. Data that looked like that already was
/// replaced by a pair that could have been converted, which is turned back
/// here.
fn risc_v(data: &mut [u8], position: u32) -> usize {
    let mut done = 0;
    while let Some(pair) = data[done..].first_chunk_mut::<8>() {
        let at = position.wrapping_add(done as u32);
        done += risc_v_pair(pair, at);
    }
    done
}

/// Converts what starts with the first byte and returns its size.
fn risc_v_pair(pair: &mut [u8; 8], at: u32) -> usize {
    const AUIPC: u32 = 0x17;
    let &mut [b0, b1, b2, b3, b4, b5, b6, b7] = pair;
    if b0 == 0xef {
        // Only calls: the link register is x1 or x5.
        if b1 & 0x0d != 0 {
            return 2;
        }
        let [t1, t2, t3] = [b1, b2, b3].map(u32::from);
        let target = (t1 & 0xf0) << 13 | t2 << 9 | t3 << 1;
        let distance = target.wrapping_sub(at);
        pair[1] = b1 & 0x0f | (distance >> 8) as u8 & 0xf0;
        pair[2] = (distance >> 16) as u8 & 0x0f
            | (distance >> 7) as u8 & 0x10
            | (distance << 4) as u8 & 0xe0;
        pair[3] = (distance >> 4) as u8 & 0x7f | (distance >> 13) as u8 & 0x80;
        return 4;
    }
    let first = u32::from_le_bytes([b0, b1, b2, b3]);
    if first & 0x7f != AUIPC {
        return 2;
    }
    let (first, second) = if first & 0xe80 != 0 {
        // The register is neither x0 nor x2. A pair uses the same one, and
        // its second instruction is not a compressed one.
        let second = u32::from_le_bytes([b4, b5, b6, b7]);
        if first >> 7 & 0x1f != second >> 15 & 0x1f || second & 3 != 3 {
            return 6;
        }
        let number = (first & 0xffff_f000).wrapping_add(second >> 20);
        (AUIPC | 2 << 7 | second << 12, number)
    } else {
        // The upper 20 bits hold the second instruction, so they start with
        // two ones and end with the register of the pair.
        let register = first >> 27;
        if first & 0x3fff != 0x3117 || register & 0x1d == 0 {
            return 4;
        }
        let distance = u32::from_be_bytes([b4, b5, b6, b7]).wrapping_sub(at);
        // The second instruction sign-extends its 12 bits.
        let high = distance.wrapping_add(0x800) & 0xffff_f000;
        (AUIPC | register << 7 | high, first >> 12 | distance << 20)
    };
    let [b0, b1, b2, b3] = first.to_le_bytes();
    let [b4, b5, b6, b7] = second.to_le_bytes();
    *pair = [b0, b1, b2, b3, b4, b5, b6, b7];
    8
}
