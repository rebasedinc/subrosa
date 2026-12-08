//! xz reader fuzz target. The stream reads in one piece and one byte at a time. Reading never panics, and both reads
//! give the same bytes and the same outcome.

#![no_main]

use std::ops::ControlFlow;

use subrosa::digest::{B3, B3Stream};
use subrosa::format::xz::{Error, Reader};

fn decompress(data: &[u8], size: usize) -> (B3, usize, Result<(), Error>) {
    let (mut reader, mut output, mut length) = (Reader::default(), B3Stream::default(), 0usize);
    for piece in data.chunks(size) {
        if let Err(error) = reader.read(piece, &mut |bytes| {
            output.update(bytes);
            length += bytes.len();
            ControlFlow::Continue(())
        }) {
            return (output.digest(), length, Err(error));
        }
    }
    (output.digest(), length, reader.finish())
}

fn run(data: &[u8]) {
    assert_eq!(
        decompress(data, data.len().max(1)),
        decompress(data, 1),
        "one read and a byte at a time differ"
    );
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
