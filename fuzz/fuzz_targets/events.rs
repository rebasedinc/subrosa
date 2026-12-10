//! Each accepted event log has one byte encoding. The timing summary counts each action or run-unit end once.
//! The critical path cannot exceed the action count. Every step must name a crate in the log.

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
