//! Plan file, shard record, and bundle fuzz target. Reading never panics. A plan that reads writes its
//! records again, and they read to the same plan, so each item keeps its ID, and the plan keeps the status of each
//! obligation and its digest. A shard record reads or names why it does not. A bundle comes from another host: its
//! manifest that reads writes again to the same bundle, and its archive gives its parts or names why it does not.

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
