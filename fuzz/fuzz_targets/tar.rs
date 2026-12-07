//! Tar reader fuzz target. The archive reads in one piece and one byte at a time. Reading never panics. Both reads
//! give the same events and outcome. Each body has its declared size before the next entry or end.

#![no_main]

use subrosa::format::tar::{Error, Event, Reader};

/// The events of `data`, in pieces of `size`: each entry with its body length, and the outcome.
fn read(data: &[u8], size: usize) -> (Vec<String>, Result<(), Error>) {
    let (mut reader, mut events, mut left) = (Reader::default(), Vec::new(), 0u64);
    for piece in data.chunks(size) {
        let result = reader.read(piece, &mut |event| match event {
            Event::Entry(entry) => {
                assert_eq!(left, 0, "an entry before the end of the body before it");
                left = entry.size;
                events.push(format!(
                    "{:?} {} {:?} {:?}",
                    entry.kind, entry.size, entry.path, entry.target
                ));
            }
            Event::Data(bytes) => {
                left = left
                    .checked_sub(bytes.len() as u64)
                    .expect("a body passes the size of its entry");
            }
            Event::End => {
                assert_eq!(left, 0, "the end before the end of a body");
                events.push("end".to_owned());
            }
        });
        if let Err(error) = result {
            return (events, Err(error));
        }
    }
    (events, reader.finish())
}

fn run(data: &[u8]) {
    assert_eq!(
        read(data, data.len().max(1)),
        read(data, 1),
        "one read and a byte at a time differ"
    );
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
