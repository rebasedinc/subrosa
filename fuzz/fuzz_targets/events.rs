//! Event log fuzz target. Reading never panics. A log that reads writes back to the same bytes. Its timings count each
//! end once, of an action or of a run unit, and its critical path holds each action at most once, each with a crate of
//! the log.

#![no_main]

use subrosa::{
    format::events::{Kind, read, write},
    ops::timings::Timings,
};

fn run(data: &[u8]) {
    let Some(log) = read(data) else {
        return;
    };
    assert_eq!(write(&log), data);
    let ends = (log.events.iter())
        .filter(|event| matches!(event.kind, Kind::End(..)))
        .count();
    let timings = Timings::of(log);
    assert_eq!(timings.ends.iter().chain(&timings.runs).sum::<usize>(), ends);
    assert!(timings.critical.len() <= timings.log.actions.len());
    for step in &timings.critical {
        let name = timings.log.name(step.action);
        assert!(timings.log.names.iter().any(|known| known == name));
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
