//! COFF object normalization, and the normalization of a GNU, BSD, or COFF Rust archive with ELF, Mach-O, or COFF link
//! metadata, stay byte-exact on repetition.

#![no_main]

use std::io::Cursor;

use subrosa::format::{archive, coff};

fn run(data: &[u8]) {
    let _ = archive::invocation_suffix(data);
    stable(data, |bytes| coff::stabilize(bytes).is_ok());
    stable(data, |bytes| archive::stabilize(&mut Cursor::new(bytes)).is_ok());
}

fn stable(data: &[u8], normalize: fn(&mut [u8]) -> bool) {
    let mut bytes = data.to_vec();
    if normalize(&mut bytes) {
        let once = bytes.clone();
        assert!(normalize(&mut bytes), "normalized bytes stay valid");
        assert_eq!(bytes, once);
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
