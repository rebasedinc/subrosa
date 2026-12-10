//! CI plans retain their item IDs, obligation statuses, and digest after serialization.
//! Bundle manifests also parse back to their original values.
//! The target passes each input to the shard and bundle archive readers.

#![no_main]

use subrosa::format::{
    bundle::{Unbundle, manifest, read_manifest},
    ci::{read, record},
};

fn run(data: &[u8]) {
    drop(record(data));
    if let Ok(bundle) = read_manifest(data) {
        assert_eq!(read_manifest(manifest(&bundle).as_bytes()), Ok(bundle));
    }
    let mut unbundle = Unbundle::default();
    if unbundle.read(data, &mut |_| {}).is_ok() {
        drop(unbundle.finish(&mut |_| {}));
    }
    let Ok(plan) = read(data) else {
        return;
    };
    assert_eq!(read(plan.lines().as_bytes()), Ok(plan));
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
