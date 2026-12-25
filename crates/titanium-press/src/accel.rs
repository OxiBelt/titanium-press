//! Hardware acceleration: which processor instructions the codecs use.
//!
//! Some hot loops of the codecs have backends that use SIMD or dedicated
//! instructions of the processor beside their portable Rust code. A
//! backend is chosen on each call from the instructions the processor
//! offers, detected at run time, and from the process-wide [`Policy`].
//! Every backend gives exactly the output of the portable code, so the
//! policy may change at any time, even in the middle of a stream.
//!
//! ```
//! use titanium_press::accel::{self, Family, Policy};
//!
//! accel::set_policy(Policy::PORTABLE);
//! assert!(!accel::backend(Family::Crc32).is_accelerated());
//! accel::set_policy(Policy::ACCELERATED);
//! ```
//!
//! Building with `--cfg titanium_press_force_soft` (in `RUSTFLAGS`)
//! removes every accelerated backend; [`backend`] then reports the
//! portable code for every family.
//!
//! Run-time detection needs the `std` feature (on by default). Without
//! it, a backend is used only if the build target has its instructions,
//! for example with `-C target-cpu` or `-C target-feature`. Targets
//! whose ABI has no vector registers, such as `x86_64-unknown-none`, use
//! the portable code only.

use core::fmt;
use core::sync::atomic::{AtomicU8, Ordering};

/// A kind of processor support that a backend uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Kind {
    /// Vector units: SSE, AVX2 and AVX-512 on x86-64, Advanced SIMD (NEON)
    /// on aarch64. Kernels that use 128-bit vector registers only to feed
    /// a dedicated instruction (carry-less multiplication) count as
    /// [`Kind::Dedicated`] alone.
    Simd,
    /// Instructions made for one job: carry-less multiplication (PCLMULQDQ,
    /// VPCLMULQDQ, PMULL), the Armv8 CRC-32 instructions and the bit
    /// manipulation extensions (BMI1, BMI2).
    Dedicated,
}

impl Kind {
    /// Every kind.
    pub const ALL: [Self; 2] = [Self::Simd, Self::Dedicated];

    const fn bit(self) -> u8 {
        match self {
            Self::Simd => 1,
            Self::Dedicated => 2,
        }
    }
}

/// Which kinds of processor support the codecs may use.
///
/// The default, [`Policy::ACCELERATED`], allows every kind: the best
/// backend the processor supports is used. A policy only restricts the
/// choice; it never makes a backend run on a processor without the
/// instructions it needs.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Policy {
    /// The allowed kinds, one bit each ([`Kind::bit`]).
    kinds: u8,
}

impl Policy {
    /// Every kind allowed.
    pub const ACCELERATED: Self = Self { kinds: 3 };

    /// No kind allowed: the portable code only.
    pub const PORTABLE: Self = Self { kinds: 0 };

    /// This policy with `kind` allowed or not.
    #[must_use]
    pub const fn with(self, kind: Kind, allowed: bool) -> Self {
        let kinds = if allowed {
            self.kinds | kind.bit()
        } else {
            self.kinds & !kind.bit()
        };
        Self { kinds }
    }

    /// Whether `kind` is allowed.
    #[must_use]
    pub const fn allows(self, kind: Kind) -> bool {
        self.kinds & kind.bit() != 0
    }

    /// Whether every kind that `backend` uses is allowed.
    #[must_use]
    pub const fn permits(self, backend: Backend) -> bool {
        backend.kinds & !self.kinds == 0
    }
}

impl Default for Policy {
    fn default() -> Self {
        Self::ACCELERATED
    }
}

impl fmt::Debug for Policy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Policy")
            .field("simd", &self.allows(Kind::Simd))
            .field("dedicated", &self.allows(Kind::Dedicated))
            .finish()
    }
}

/// The process-wide policy.
static POLICY: AtomicU8 = AtomicU8::new(Policy::ACCELERATED.kinds);

/// Sets the process-wide policy. A call that is running may switch to the
/// new policy's backends part-way, at a block boundary for example; its
/// output is the same either way.
pub fn set_policy(policy: Policy) {
    POLICY.store(policy.kinds, Ordering::Relaxed);
}

/// The process-wide policy.
#[must_use]
pub fn policy() -> Policy {
    Policy {
        kinds: POLICY.load(Ordering::Relaxed),
    }
}

/// A group of operations whose backends are chosen together.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Family {
    /// CRC-32 ([`Crc32`](crate::checksum::Crc32)).
    Crc32,
    /// Adler-32 ([`Adler32`](crate::checksum::Adler32)).
    Adler32,
    /// The DEFLATE decoder's main loop.
    Inflate,
    /// The loop of the Zstandard decoder that decodes and copies matches, for
    /// blocks that are decoded one after the other.
    ZstdDecode,
    /// The match search of the Zstandard encoder at the levels 1 and 2 and at
    /// those below 0.
    ZstdEncode,
}

impl Family {
    /// Every family.
    pub const ALL: [Self; 5] = [
        Self::Crc32,
        Self::Adler32,
        Self::Inflate,
        Self::ZstdDecode,
        Self::ZstdEncode,
    ];
}

/// A backend: the portable code or a kernel for some processor features.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Backend {
    name: &'static str,
    /// The kinds it uses, one bit each ([`Kind::bit`]).
    kinds: u8,
}

impl Backend {
    /// The portable Rust code, which every family has.
    pub const PORTABLE: Self = Self {
        name: "portable",
        kinds: 0,
    };

    /// A backend named `name` that uses `kinds`.
    #[allow(dead_code, reason = "used by the architecture backends")]
    pub(crate) const fn new(name: &'static str, kinds: &[Kind]) -> Self {
        let mut bits = 0;
        let mut i = 0;
        while i < kinds.len() {
            bits |= kinds[i].bit();
            i += 1;
        }
        Self { name, kinds: bits }
    }

    /// Its name, such as `portable` or `x86-64 pclmulqdq`.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// Whether it uses `kind`.
    #[must_use]
    pub const fn uses(&self, kind: Kind) -> bool {
        self.kinds & kind.bit() != 0
    }

    /// Whether it uses any processor support beyond the portable code.
    #[must_use]
    pub const fn is_accelerated(&self) -> bool {
        self.kinds != 0
    }
}

impl fmt::Display for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

/// The backend that a call of `family` would use now, under the current
/// policy on this processor.
#[must_use]
pub fn backend(family: Family) -> Backend {
    match family {
        Family::Crc32 => crate::checksum::crc32_backend(),
        Family::Adler32 => crate::checksum::adler32_backend(),
        Family::Inflate => crate::deflate::inflate_backend(),
        Family::ZstdDecode => crate::zstd::decode_backend(),
        Family::ZstdEncode => crate::zstd::encode_backend(),
    }
}

/// Whether the processor has a target feature: detected at run time with
/// the `std` feature, otherwise whether the build enables it, in which
/// case all of the crate's code already relies on it.
#[cfg(any(
    all(target_arch = "x86_64", target_feature = "sse2"),
    all(target_arch = "aarch64", target_feature = "neon")
))]
macro_rules! has_feature {
    ($feature:tt) => {{
        #[cfg(all(feature = "std", target_arch = "x86_64"))]
        let has = std::arch::is_x86_feature_detected!($feature);
        #[cfg(all(feature = "std", target_arch = "aarch64"))]
        let has = std::arch::is_aarch64_feature_detected!($feature);
        #[cfg(not(feature = "std"))]
        let has = cfg!(target_feature = $feature);
        has
    }};
}
#[cfg(any(
    all(target_arch = "x86_64", target_feature = "sse2"),
    all(target_arch = "aarch64", target_feature = "neon")
))]
pub(crate) use has_feature;

/// A kernel of a family: its backend, whether the processor supports it,
/// and the kernel itself.
pub(crate) type Candidate<K> = (Backend, fn() -> bool, K);

/// The first of `candidates` (the best first) that the policy permits and
/// the processor supports, or `None` for the portable code.
pub(crate) fn select<K: Copy>(candidates: &[Candidate<K>]) -> Option<(Backend, K)> {
    if cfg!(titanium_press_force_soft) {
        return None;
    }
    let policy = policy();
    candidates
        .iter()
        .find(|(backend, supported, _)| policy.permits(*backend) && supported())
        .map(|&(backend, _, kernel)| (backend, kernel))
}

/// The kernels of `candidates` that this processor supports, whatever the
/// policy: the tests compare each of them with the portable code.
#[cfg(test)]
pub(crate) fn supported<K: Copy>(candidates: &[Candidate<K>]) -> Vec<(Backend, K)> {
    candidates
        .iter()
        .filter(|(_, supported, _)| supported())
        .map(|&(backend, _, kernel)| (backend, kernel))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIMD: Backend = Backend::new("simd", &[Kind::Simd]);
    const BOTH: Backend = Backend::new("both", &[Kind::Simd, Kind::Dedicated]);

    #[test]
    fn policy_permits_backends_by_kind() {
        assert!(Policy::PORTABLE.permits(Backend::PORTABLE));
        assert!(!Policy::PORTABLE.permits(SIMD));
        let simd_only = Policy::PORTABLE.with(Kind::Simd, true);
        assert!(simd_only.permits(SIMD));
        assert!(!simd_only.permits(BOTH));
        assert!(Policy::ACCELERATED.permits(BOTH));
        assert_eq!(Policy::ACCELERATED.with(Kind::Dedicated, false), simd_only);
        assert_eq!(Policy::default(), Policy::ACCELERATED);
        assert!(BOTH.uses(Kind::Dedicated) && !SIMD.uses(Kind::Dedicated));
        assert!(!Backend::PORTABLE.is_accelerated());
    }

    #[test]
    fn select_takes_the_first_permitted_and_supported_kernel() {
        let candidates: [Candidate<u8>; 3] =
            [(BOTH, || false, 1), (SIMD, || true, 2), (BOTH, || true, 3)];
        // The global policy is left at its default by every test.
        let chosen = select(&candidates).map(|(_, k)| k);
        if cfg!(titanium_press_force_soft) {
            assert_eq!(chosen, None);
        } else {
            assert_eq!(chosen, Some(2));
        }
        assert_eq!(supported(&candidates).len(), 2);
    }

    #[test]
    fn every_family_has_a_backend() {
        for family in Family::ALL {
            let backend = backend(family);
            assert!(policy().permits(backend), "{family:?}: {backend}");
        }
    }
}
