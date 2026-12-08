//! Slot record fuzzing: each accepted stat record and each accepted slot lock of the current version has one
//! encoding, and each generated stat record reads unchanged.

#![no_main]

use subrosa::{
    digest::B3,
    format::{
        record,
        slot::{self, MAX, Snapshot, Stats},
    },
};

fn run(data: &[u8]) {
    if let Some(snapshot) = Snapshot::read(data) {
        assert_eq!(snapshot.write(&mut [0; MAX]), Some(data));
    }
    if data.len() <= MAX {
        let mut framed = record::start(slot::KIND);
        framed.extend_from_slice(data);
        let mut old = record::start((slot::KIND.0, 1));
        old.extend_from_slice(data);
        let frame = record::seal(framed);
        if let Some(snapshot) = Snapshot::read(&frame) {
            assert_eq!(snapshot.write(&mut [0; MAX]), Some(frame.as_slice()));
        }
        // A frame of the first version has another layout, so it never reads.
        assert_eq!(Snapshot::read(&record::seal(old)), None);
    }
    if let Some(stats) = Stats::read(data) {
        assert_eq!(stats.write().as_deref(), Some(data));
    }
    let word = |chunk: &[u8], at: usize| {
        let bytes = chunk.get(at..at + 8).and_then(|bytes| bytes.try_into().ok());
        u64::from_le_bytes(bytes.unwrap_or_default())
    };
    // A file of a record changed before the seal time, so the generated seal time is after each change time.
    let files: Vec<_> = (data.chunks(40).take(64))
        .map(|chunk| {
            let changed = word(chunk, 32).cast_signed().min(i64::MAX - 1);
            let mode = u32::try_from(word(chunk, 24) >> 32).unwrap_or_default();
            let tuple = (
                word(chunk, 0),
                word(chunk, 8),
                word(chunk, 16),
                word(chunk, 24).cast_signed(),
                changed,
                mode,
            );
            (tuple, B3::of(chunk))
        })
        .collect();
    let stats = Stats {
        tree: B3::of(data),
        sealed: files.iter().map(|(tuple, _)| tuple.4 + 1).max().unwrap_or_default(),
        files,
    };
    let record = stats.write().expect("each file changed before the seal time");
    assert_eq!(Stats::read(&record), Some(stats));
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
