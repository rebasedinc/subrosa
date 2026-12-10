//! Encoding an accepted test history note must reproduce its original bytes.

#![no_main]

use subrosa::exec::History;

fn run(data: &[u8]) {
    if let Some(note) = History::read(data) {
        assert_eq!(note.bytes(), data);
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
