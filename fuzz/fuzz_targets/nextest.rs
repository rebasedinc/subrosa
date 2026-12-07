//! Nextest configuration fuzz target. The input is `.config/nextest.toml` of a new
//! workspace of one package with a library and a test, which `sr import` translates and loads. The conversion ends, and
//! the import succeeds: a `[test]` text that the manifest reader refuses fails the verification load of the import.

#![no_main]

use std::{fs, sync::LazyLock};

use subrosa::{ops::import::import, sys::rt::Runtime};

/// The runtime of each input of this process. Rust never drops a static. It drops a `thread_local!` value of the main
/// thread at the exit of the process. On Windows, that exit first ends each worker thread, so the drop waits for them
/// with no end.
static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().expect("fuzz runtime"));

fn run(data: &[u8]) {
    let dir = &std::env::temp_dir().join(format!("sr-fuzz-nextest-{}", std::process::id()));
    for sub in [".config", "src", "tests"] {
        fs::create_dir_all(dir.join(sub)).expect("scratch directory");
    }
    let package = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n";
    for (file, text) in [
        ("Cargo.toml", package.as_bytes()),
        ("src/lib.rs", b""),
        ("tests/it.rs", b""),
    ] {
        fs::write(dir.join(file), text).expect("writable scratch");
    }
    fs::write(dir.join(".config/nextest.toml"), data).expect("writable scratch");
    let set = [("index", ""), ("dist", ""), ("offline", "true")].map(|(key, value)| (key.to_owned(), value.to_owned()));
    let result = RUNTIME.run(async |context| import(context, dir, &Default::default(), &set).await);
    fs::remove_dir_all(dir).expect("removable scratch");
    if let Err(errors) = result {
        let errors: Vec<String> = (errors.iter())
            .map(|error| format!("{} {}", error.code, error.message))
            .collect();
        panic!("the import of {:?} fails: {errors:?}", String::from_utf8_lossy(data));
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
