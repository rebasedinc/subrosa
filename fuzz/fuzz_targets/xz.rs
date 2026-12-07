//! xz reader fuzz target. The stream reads in one piece and one byte at a time. Reading never panics, and both reads
//! give the same bytes and the same outcome.

#![no_main]

use std::ops::ControlFlow;

use subrosa::format::xz::{Error, Reader};

fn decompress(data: &[u8], size: usize) -> (Vec<u8>, Result<(), Error>) {
    let (mut reader, mut output) = (Reader::default(), Vec::new());
    for piece in data.chunks(size) {
        if let Err(error) = reader.read(piece, &mut |bytes| {
            output.extend_from_slice(bytes);
            ControlFlow::Continue(())
        }) {
            return (output, Err(error));
        }
    }
    (output, reader.finish())
}

fn run(data: &[u8]) {
    assert_eq!(
        decompress(data, data.len().max(1)),
        decompress(data, 1),
        "one read and a byte at a time differ"
    );
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
