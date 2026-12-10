//! Each input goes through the native and `Cargo.lock` readers.
//! The state decoder must consume the full encoding of each native lock.
//! A complete lock and either side of a merge must retain their values after decoding.
//! The text format also preserves the lock unless a merge side contains a short edge that identifies no single record.

#![no_main]

use subrosa::format::{
    lock::{Lock, Read, cargo, read, write},
    state::{Decoder, Persist, Writer},
};

fn run(data: &[u8]) {
    drop(cargo::read(data));
    let sides = match read(data) {
        Ok(Read::One(lock)) => vec![lock],
        Ok(Read::Merge(ours, theirs)) => vec![ours, theirs],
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
        let records = (lock.packages.iter()).chain(lock.solutions.iter().flat_map(|(_, records)| records));
        let bindings = (lock.bindings.iter()).flat_map(|(_, members)| members.iter().flat_map(|(_, deps)| deps));
        let mut edges = (lock.members.iter().flat_map(|member| &member.deps))
            .chain(records.flat_map(|record| &record.deps))
            .chain(bindings);
        if edges.any(|edge| !edge.contains(' ')) {
            continue;
        }
        let written = write(&lock);
        assert_eq!(
            read(written.as_bytes()),
            Ok(Read::One(lock)),
            "{data:?} writes as {written}"
        );
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
