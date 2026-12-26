//! Reading an xz stream one byte at a time must give the same result as one whole read. When no byte breaks a rule, the
//! digest and the length of the output are the same too. A read that fails can keep its last bytes from the sink.

#![no_main]

use std::ops::ControlFlow;

use subrosa::digest::{B3, B3Stream};
use subrosa::format::xz::{ErrorKind, Reader};

fn decompress(data: &[u8], size: usize) -> Result<(B3, usize, Result<(), ErrorKind>), ErrorKind> {
    let (mut reader, mut output, mut length) = (Reader::default(), B3Stream::default(), 0usize);
    for piece in data.chunks(size) {
        reader.read(piece, &mut |bytes| {
            output.update(bytes);
            length += bytes.len();
            ControlFlow::Continue(())
        })?;
    }
    Ok((output.digest(), length, reader.finish()))
}

fn run(data: &[u8]) {
    assert_eq!(
        decompress(data, data.len().max(1)),
        decompress(data, 1),
        "one read and a byte at a time differ"
    );
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
