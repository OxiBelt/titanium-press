//! Reads and comparisons of the input.
//!
//! Indices are 32 bits wide, which lets the compiler check a read with a
//! single comparison.

/// The 8 bytes of `data` from `at`, little-endian, or 0 if there are fewer.
#[inline(always)]
pub(super) fn u64_at(data: &[u8], at: u32) -> u64 {
    let at = at as usize;
    match data.get(at..at + 8).and_then(|bytes| bytes.first_chunk()) {
        Some(bytes) => u64::from_le_bytes(*bytes),
        None => 0,
    }
}

/// The 4 bytes of `data` from `at`, little-endian, or 0 if there are fewer.
#[inline(always)]
pub(super) fn u32_at(data: &[u8], at: u32) -> u32 {
    let at = at as usize;
    match data.get(at..at + 4).and_then(|bytes| bytes.first_chunk()) {
        Some(bytes) => u32::from_le_bytes(*bytes),
        None => 0,
    }
}

/// How many bytes from `at` to the end of `data` repeat those from `from`,
/// which is in front of it.
#[inline]
pub(super) fn common(data: &[u8], from: u32, at: u32) -> u32 {
    let (Some(old), Some(new)) = (data.get(from as usize..), data.get(at as usize..)) else {
        return 0;
    };
    let mut len = 0;
    let (new_words, rest) = new.as_chunks::<8>();
    for (old, new) in old.as_chunks::<8>().0.iter().zip(new_words) {
        let differ = u64::from_le_bytes(*old) ^ u64::from_le_bytes(*new);
        if differ != 0 {
            return len + differ.trailing_zeros() / 8;
        }
        len += 8;
    }
    let old = &old[len as usize..];
    let equal = old.iter().zip(rest).take_while(|(old, new)| old == new);
    len + equal.count() as u32
}

/// How many bytes in front of `at` repeat those in front of `from`, which is
/// in front of it: at most `most`.
#[inline(always)]
pub(super) fn common_before(data: &[u8], from: u32, at: u32, most: u32) -> u32 {
    let old = data.get(..from as usize).unwrap_or(&[]).iter().rev();
    let new = data.get(..at as usize).unwrap_or(&[]).iter().rev();
    let equal = old
        .zip(new)
        .take(most as usize)
        .take_while(|(old, new)| old == new);
    equal.count() as u32
}
