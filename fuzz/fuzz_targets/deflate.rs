//! deflate writer fuzz target. `compress` gives one member, and our reader inflates it back to the input.

#![no_main]

use std::ops::ControlFlow;

use subrosa::format::gzip::{Reader, compress};

fn run(data: &[u8]) {
    let member = compress(data);
    let (mut reader, mut output) = (Reader::default(), Vec::new());
    let read = reader.read(&member, &mut |bytes| {
        output.extend_from_slice(bytes);
        ControlFlow::Continue(())
    });
    assert_eq!(read.and_then(|()| reader.finish()), Ok(()), "the member does not read");
    assert!(output == data, "the member inflates to other bytes");
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
