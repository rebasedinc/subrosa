//! A panic location must have a positive line and column.
//! The hook's output must parse to the same panic with or without a thread ID.

#![no_main]

use subrosa::exec::{Panic, panicked};

fn run(data: &[u8]) {
    let Ok(line) = std::str::from_utf8(data) else {
        return;
    };
    let Some(panic) = panicked(line) else {
        return;
    };
    assert!(panic.line > 0 && panic.column > 0, "{line:?}");
    let Panic {
        thread,
        file,
        line: number,
        column,
    } = panic;
    let written = format!("thread '{thread}' panicked at {file}:{number}:{column}:");
    assert_eq!(panicked(&written), Some(panic), "{line:?}");
    let identified = format!("thread '{thread}' (7) panicked at {file}:{number}:{column}:");
    assert_eq!(panicked(&identified), Some(panic), "{line:?}");
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
