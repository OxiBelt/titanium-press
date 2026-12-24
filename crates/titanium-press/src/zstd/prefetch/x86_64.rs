//! The hint of x86-64 processors.

#![allow(unsafe_code)]

use core::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};

/// Asks for the cache line at the start of `value`.
#[inline(always)]
pub(in crate::zstd) fn prefetch<T: ?Sized>(value: &T) {
    // SAFETY: the instruction only gives a hint, whatever the address, and
    // every processor with SSE has it, which the module needs to be there.
    unsafe { _mm_prefetch::<_MM_HINT_T0>((&raw const *value).cast()) }
}
