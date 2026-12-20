//! The `checksum` experiment: CRC-32 and Adler-32 over each input, by
//! titanium-press under its current policy and with the portable code
//! only, and by libdeflate.

use titanium_press::accel::{self, Family, Policy};
use titanium_press::checksum::{Adler32, Crc32};

use crate::experiments::{fail, row};
use crate::timing::measure;
use crate::{Config, Input, Row};

type ChecksumFn = fn(&[u8]) -> u32;

const CHECKSUMS: &[(&str, Family, ChecksumFn, ChecksumFn)] = &[
    ("crc32", Family::Crc32, Crc32::checksum, libdeflater::crc32),
    (
        "adler32",
        Family::Adler32,
        Adler32::checksum,
        libdeflater::adler32,
    ),
];

pub(crate) fn checksum(input: &Input, config: &Config, rows: &mut Vec<Row>) {
    let data = &input.data;
    let policy = accel::policy();
    for &(mode, family, ours, theirs) in CHECKSUMS {
        let want = theirs(data);
        let mut runs: Vec<(String, ChecksumFn, Policy)> = vec![(
            format!("titanium-press [{}]", accel::backend(family)),
            ours,
            policy,
        )];
        if accel::backend(family).is_accelerated() {
            runs.push(("titanium-press [portable]".into(), ours, Policy::PORTABLE));
        }
        runs.push(("libdeflate".into(), theirs, policy));
        for (name, f, run_policy) in runs {
            accel::set_policy(run_policy);
            if f(data) != want {
                fail(&format!("{name} {mode} on {}", input.name));
            }
            let sample = measure(config.budget, || f(data));
            accel::set_policy(policy);
            rows.push(row(
                "checksum",
                input,
                &name,
                mode,
                String::new(),
                0,
                sample,
                0,
            ));
        }
    }
}
