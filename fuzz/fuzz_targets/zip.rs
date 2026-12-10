//! Extracting a ZIP entry must respect the byte limit. A limit one byte below a nonempty entry's size must fail.

#![no_main]

use subrosa::format::zip::file;

fn run(data: &[u8]) {
    const LIMIT: u64 = 1 << 20;
    if let Ok(bytes) = file(data, "dir/text.txt", LIMIT) {
        let length = bytes.len() as u64;
        assert!(length <= LIMIT);
        if let Some(smaller) = length.checked_sub(1) {
            assert!(file(data, "dir/text.txt", smaller).is_err());
        }
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
