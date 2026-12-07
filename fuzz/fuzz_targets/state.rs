//! State file fuzz target. Loading never panics and never allocates more than
//! the input backs. The input can be a whole file, which tests the header
//! checks. It can also be the body of an intact file, which tests the node
//! table, front-coded keys, stamps, dependency lists, and value ranges. A body
//! that the engine accepts loads again after a second seal. The save that a
//! header names never panics, and it names the generation that the
//! header check reads.

#![no_main]

use std::sync::LazyLock;

use subrosa::{
    engine::Engine,
    format::{
        record, slot,
        state::{self, Header},
    },
    project::QUERIES,
    sys::rt::Runtime,
};

const BUILD: &str = "fuzz";

/// The runtime of each input of this process. Rust never drops a static. It drops a `thread_local!` value of the main
/// thread at the exit of the process. On Windows, that exit first ends each worker thread, so the drop waits for them
/// with no end.
static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().expect("fuzz runtime"));

fn run(data: &[u8]) {
    if data.len() <= slot::MAX {
        let mut framed = record::start(slot::KIND);
        framed.extend_from_slice(data);
        let mut old = record::start((slot::KIND.0, 1));
        old.extend_from_slice(data);
        for frame in [data, &record::seal(framed)] {
            if let Some(snapshot) = slot::Snapshot::read(frame) {
                assert_eq!(snapshot.write(&mut [0; slot::MAX]), Some(frame));
            }
        }
        // A frame of the first version has another layout, so it never reads.
        assert_eq!(slot::Snapshot::read(&record::seal(old)), None);
    }
    RUNTIME.run(async |runtime| {
        let load = async |bytes: Vec<u8>| {
            let size = bytes.len() as u64;
            Engine::load(
                runtime,
                std::io::Cursor::new(bytes),
                size,
                BUILD,
                QUERIES,
                Default::default(),
            )
            .await
        };
        load(data.to_vec()).await.ok();
        // Two readers of one header agree.
        let saved = state::saved(data);
        if let Ok((header, _)) = state::open(data, BUILD) {
            assert_eq!(saved.map(|saved| saved.generation), Some(header.generation));
        }
        let seal = |generation| {
            let header = Header {
                build: BUILD.to_owned(),
                boot: String::new(),
                generation,
                revision: 1,
            };
            let mut file = state::header(&header, Vec::new());
            let start = file.len();
            file.extend_from_slice(data);
            state::seal(&mut file, start);
            file
        };
        let sealed = seal(1);
        assert_eq!(state::saved(&sealed).map(|saved| saved.generation), Some(1));
        if load(sealed).await.is_ok() {
            assert!(
                load(seal(2)).await.is_ok(),
                "an accepted body must load under any header"
            );
        }
    })
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
