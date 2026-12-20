#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| titanium_press_fuzz::deflate_roundtrip(data));
