//! zip reader fuzz target. The read of one file of any archive ends, and never panics.

#![no_main]

use subrosa::format::zip::file;

fn run(data: &[u8]) {
    // The result is not the property: the read must end with no panic.
    let _ = file(data, "dir/text.txt", 1 << 20);
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
