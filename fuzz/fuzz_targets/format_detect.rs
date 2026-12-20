#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| titanium_press_fuzz::format_detect(data));
