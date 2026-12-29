//! A download can split the header, a block or the final checksum at any byte.
//! Each split must give the same verified output or the same refusal.

#![no_main]

use std::ops::ControlFlow;

use subrosa::{
    digest::{B3, B3Stream},
    format::bzip2::{ErrorKind, Reader},
};

fn decode(data: &[u8], size: usize) -> Result<B3, ErrorKind> {
    let mut reader = Reader::new(data.len() as u64 + 1, 1 << 20);
    let mut digest = B3Stream::default();
    for piece in data.chunks(size) {
        reader.read(piece, &mut |bytes| {
            digest.update(bytes);
            ControlFlow::Continue(())
        })?;
    }
    reader.finish()?;
    Ok(digest.digest())
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    assert_eq!(decode(data, data.len().max(1)), decode(data, 1));
});
