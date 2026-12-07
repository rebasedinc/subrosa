use super::{Action, End, Event, Kind, Log, Wait, Why, read, write};

/// A log by hand from the table of the module doc: four actions over two crates. `util` takes an earlier result. The
/// library `app` gives its metadata, then fails, so its binary, which needs it, is skipped. The tests of `util` run, then wait for a producer.
/// The last action counts as a run unit.
/// The reasons hold each kind once. 300, 290, 301, 302, 303, and 305 are two-byte varints.
const BYTES: &[u8] =
    b"sr-events\x09\x051-2-3\x01\x02\x02\x04util\x03app\x04\x00\x00\x01\x01\x00\x01\x01\x01\x00\x01\x00\
\x01\x0e\x00\x00\x00\x05\x00\x04\x00\x06\x01\x00\x07\x03\x00\x08\x01\x0a\x09\x01\x01\x0a\x01\x02\x64\x01\x08\xac\x02\x01\x05\xa2\x02\
\xac\x02\x02\x06\x00\xad\x02\x03\x01\xae\x02\x03\x02\xaf\x02\x03\x07\xb1\x02\x03\x03\x03\
\x09\x01\x00\x03\x01\x0asrc/lib.rs\x01\x02\x04PATH\x03\x03\x03std\x01\x04\x0bopt-level=3\x03\x05\x01\x06\x04util\
\x01\x08\x06socket\x03\x07";

fn log() -> Log {
    let event = |at, action, kind| Event { at, action, kind };
    let action = |name, needs: &[u32]| Action {
        name,
        needs: needs.to_vec(),
    };
    Log {
        operation: "1-2-3".to_owned(),
        generation: 1,
        tokens: 2,
        names: vec!["util".to_owned(), "app".to_owned()],
        actions: vec![action(0, &[]), action(1, &[0]), action(1, &[1]), action(0, &[0])],
        tests: 1,
        events: vec![
            event(0, 0, Kind::Wait(Wait::Lane)),
            event(5, 0, Kind::End(End::Reused, 0)),
            event(6, 1, Kind::Wait(Wait::Lane)),
            event(7, 3, Kind::Wait(Wait::Lane)),
            event(8, 1, Kind::Wait(Wait::Claim)),
            event(9, 1, Kind::Wait(Wait::Token)),
            event(10, 1, Kind::Start),
            event(100, 1, Kind::Metadata),
            event(300, 1, Kind::End(End::Failed, 290)),
            event(300, 2, Kind::End(End::Skipped, 0)),
            event(301, 3, Kind::Wait(Wait::Token)),
            event(302, 3, Kind::Start),
            event(303, 3, Kind::Wait(Wait::Producer)),
            event(305, 3, Kind::End(End::Ran, 3)),
        ],
        reasons: vec![
            (1, Why::New),
            (3, Why::File("src/lib.rs".to_owned())),
            (1, Why::Variable("PATH".to_owned())),
            (3, Why::Feature("std".to_owned())),
            (1, Why::Flag("opt-level=3".to_owned())),
            (3, Why::Toolchain),
            (1, Why::Output("util".to_owned())),
            (1, Why::Impure("socket".to_owned())),
            (3, Why::Inputs),
        ],
    }
}

/// Contract (module doc): log fields follow the table's order and encoding. Event and reason kinds use one byte.
/// Reasons retain their input text. Catches reordered fields, incorrect kind bytes, unreadable
/// kinds, and durations on events other than ends. Oracle: the bytes of [`BYTES`], written by hand from the table.
#[test]
fn a_log_has_the_bytes_of_its_table() {
    assert_eq!(write(&log()), BYTES);
    assert_eq!(read(BYTES), Some(log()));
    assert_eq!((log().name(3), log().planned()), ("util", 3));
}

/// Contract: event records distinguish the CPU, memory, pressure, and exclusive machine waits, and a CPU wait is no
/// token wait. Catches a collapsed wait reason or a changed wire tag. Oracle: tags 11, 12, 13, and 14, encoded by hand.
#[test]
fn machine_waits_keep_their_reason() {
    let bytes =
        b"sr-events\x09\x01x\x00\x01\x01\x01a\x01\x00\x00\x00\x04\x00\x00\x0b\x01\x00\x0c\x02\x00\x0d\x03\x00\x0e\x00";
    let log = Log {
        operation: "x".to_owned(),
        generation: 0,
        tokens: 1,
        names: vec!["a".to_owned()],
        actions: vec![Action {
            name: 0,
            needs: Vec::new(),
        }],
        tests: 0,
        events: vec![
            Event {
                at: 0,
                action: 0,
                kind: Kind::Wait(Wait::Memory),
            },
            Event {
                at: 1,
                action: 0,
                kind: Kind::Wait(Wait::Pressure),
            },
            Event {
                at: 2,
                action: 0,
                kind: Kind::Wait(Wait::Exclusive),
            },
            Event {
                at: 3,
                action: 0,
                kind: Kind::Wait(Wait::Cpu),
            },
        ],
        reasons: Vec::new(),
    };
    assert_eq!(read(bytes), Some(log.clone()));
    assert_eq!(write(&log), bytes);
    assert_eq!(
        [Wait::Cpu, Wait::Memory, Wait::Pressure, Wait::Exclusive].map(Wait::reason),
        ["cpu", "memory", "pressure", "exclusive"]
    );
}

/// Contract (module doc): the reader rejects each log that the writer does not write. Catches table overruns, unknown
/// event or reason kinds, decreasing times, and ignored bytes after the end. Oracle: each case changes one byte of
/// [`BYTES`] by hand, at an offset that the table gives.
#[test]
fn a_log_that_the_writer_does_not_write_does_not_read() {
    let changed = |offset: usize, byte: u8| {
        let mut bytes = BYTES.to_vec();
        bytes[offset] = byte;
        bytes
    };
    let cases = [
        ("another magic", changed(8, b'z')),
        ("another version", changed(9, 1)),
        ("a name past the names", changed(31, 2)),
        ("a need past the actions", changed(33, 4)),
        ("more run units than actions", changed(40, 5)),
        ("an event of an action past the actions", changed(43, 4)),
        ("a kind past 14", changed(44, 15)),
        ("a time before the time before it", changed(49, 4)),
        ("a reason of an action past the actions", changed(BYTES.len() - 2, 4)),
        ("a reason past 9", changed(BYTES.len() - 1, 10)),
        ("a byte after the end", [BYTES, &[0]].concat()),
        ("a cut end", BYTES[..BYTES.len() - 1].to_vec()),
    ];
    for (case, bytes) in cases {
        assert_eq!(read(&bytes), None, "{case}");
    }
}
