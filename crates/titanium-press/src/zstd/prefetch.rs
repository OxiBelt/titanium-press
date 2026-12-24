//! A hint to the processor that memory will be needed soon.

#[cfg(all(
    target_arch = "x86_64",
    target_feature = "sse",
    not(titanium_press_force_soft)
))]
mod x86_64;

#[cfg(all(
    target_arch = "x86_64",
    target_feature = "sse",
    not(titanium_press_force_soft)
))]
pub(super) use x86_64::prefetch;

/// Does nothing: there is no hint for this processor.
#[cfg(not(all(
    target_arch = "x86_64",
    target_feature = "sse",
    not(titanium_press_force_soft)
)))]
#[inline(always)]
pub(super) const fn prefetch<T: ?Sized>(_: &T) {}
