//! Each input goes through the native and `Cargo.lock` readers.
//! The state decoder must consume the full encoding of each native lock.
//! A complete lock and either side of a merge must retain their values after decoding.
//! The text format also preserves the lock. The text of a merge side can be no lock, because the side can name a record
//! that only the other side holds.

#![no_main]

use subrosa::format::{
    lock::{Lock, Read, cargo, read, write},
    state::{Decoder, Persist, Writer},
};

fn run(data: &[u8]) {
    drop(cargo::read(data));
    let (sides, whole) = match read(data) {
        Ok(Read::One(lock)) => (vec![lock], true),
        Ok(Read::Merge(ours, theirs)) => (vec![ours, theirs], false),
        Err(_) => return,
    };
    for lock in sides {
        let mut state = Writer::default();
        lock.encode(&mut state);
        let state = state.finish();
        let mut d = Decoder::new(&state);
        assert_eq!(
            (Lock::decode(&mut d).as_ref(), d.rest()),
            (Some(&lock), &[][..]),
            "{data:?} decodes from its state encoding as another lock"
        );
        let written = write(&lock);
        let again = read(written.as_bytes());
        if whole || again.is_ok() {
            assert_eq!(again, Ok(Read::One(lock)), "{data:?} writes as {written}");
        }
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
