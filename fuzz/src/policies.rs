//! Shared pieces of the harnesses that compare the accelerated backends
//! ([`titanium_press::accel`]) with the portable code: the policies they
//! run under, a per-call choice among them, and a guard that restores the
//! process-wide policy.
//!
//! The policy is process-wide. libFuzzer runs one input at a time in a
//! process, and the stable seed run calls the harnesses one after another,
//! so a harness may set it freely while it runs; [`Restore`] sets it back
//! when the harness returns.

use titanium_press::accel::{self, Kind, Policy};

/// Every combination of the kinds: the portable code first, then every
/// kind allowed, then without SIMD (the dedicated instructions alone, such
/// as BMI2 or carry-less multiplication), then without the dedicated
/// instructions (SIMD alone).
pub(crate) const POLICIES: [Policy; 4] = [
    Policy::PORTABLE,
    Policy::ACCELERATED,
    Policy::ACCELERATED.with(Kind::Simd, false),
    Policy::ACCELERATED.with(Kind::Dedicated, false),
];

/// The policy of call number `call` of a run that changes the policy on
/// every call: two bits of `bits` per call, cycling after 32 calls.
pub(crate) fn mixed(bits: u64, call: usize) -> Policy {
    POLICIES[(bits >> (call % 32 * 2)) as usize & 3]
}

/// Restores the process-wide policy it found when dropped.
pub(crate) struct Restore(Policy);

impl Restore {
    /// Remembers the current policy.
    pub(crate) fn new() -> Self {
        Self(accel::policy())
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        accel::set_policy(self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policies_cover_every_combination() {
        for (i, policy) in POLICIES.iter().enumerate() {
            for later in &POLICIES[i + 1..] {
                assert_ne!(policy, later);
            }
        }
        assert_eq!(mixed(0b10_01_11, 0), POLICIES[3]);
        assert_eq!(mixed(0b10_01_11, 2), POLICIES[2]);
        assert_eq!(mixed(0b10_01_11, 33), POLICIES[1]);
    }
}
