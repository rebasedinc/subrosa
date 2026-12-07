//! Claim metadata fuzzing: every accepted record has one encoding, and each generated valid value reads unchanged.

#![no_main]

use subrosa::{
    digest::B3,
    format::claim::{Metadata, read, write},
};

fn run(data: &[u8]) {
    if let Some(metadata) = read(data) {
        assert_eq!(write(&metadata), data);
    }
    const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-";
    let digest = B3::of(data);
    let stem: String = data
        .iter()
        .take(200)
        .map(|byte| char::from(LETTERS[usize::from(*byte) % 64]))
        .collect();
    let metadata = Metadata {
        dir: format!("out/{}", digest.hex().digits(64)),
        name: format!("lib{stem}.rmeta"),
        digest,
    };
    assert_eq!(read(&write(&metadata)), Some(metadata));
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
