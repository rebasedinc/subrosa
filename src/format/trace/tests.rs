use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6};

use super::{
    Call, Contact, Event, Held, Joined, Made, Record, Start, UNSEEN_ENVIRONMENT, UNSEEN_PLACE, Validation, parse,
};

/// The bytes of a record by hand, in the form that the tracer writes: the magic word, the length, the flags, the
/// process 7 that started at 9, then a frame for each event: its length, the event, and zeros up to a multiple of 4.
fn record(flags: u32, events: &[&[u8]]) -> Vec<u8> {
    let mut frames = Vec::new();
    for event in events {
        frames.extend_from_slice(&u32::try_from(event.len()).unwrap().to_le_bytes());
        frames.extend_from_slice(event);
        frames.resize(frames.len().next_multiple_of(4), 0);
    }
    let length = u32::try_from(24 + frames.len()).unwrap();
    [
        &b"SRT1"[..],
        &length.to_le_bytes(),
        &flags.to_le_bytes(),
        &7u32.to_le_bytes(),
        &9u64.to_le_bytes(),
        &frames,
    ]
    .concat()
}

/// Contract (module doc and `tracer/src/lib.rs` table): records retain their program, their process, and their ordered
/// events, and no event of `-`. Start events retain token, directory, program, and arguments. A read, a listing, and an
/// update with the identity of their file (`o`, `l`, `u`) hold four little-endian numbers of 8 bytes before the path. A
/// call that made a directory (`w`) or a link (`y`) differs from each other write. An image ended when
/// its record holds `Z`, or a start that replaced it and did not fail. Catches misplaced fields, missing start arguments,
/// incorrect counts, a frame read at a wrong offset, an identity read in another order or with no path, and images
/// treated as ended after failed starts. Oracle: the bytes by hand, in the form that the tracer writes.
#[test]
fn a_record_reads_each_event_of_the_table() {
    let events: [&[u8]; 32] = [
        b"H0.1\0/bin/cc\0",
        b"R/a\0",
        // The file 0x0102 of 0x0304 bytes, which changed at 0x0506 and opened at 0x0708.
        b"o\x02\x01\0\0\0\0\0\0\x04\x03\0\0\0\0\0\0\x06\x05\0\0\0\0\0\0\x08\x07\0\0\0\0\0\0/o\0",
        b"L/b\0",
        b"l\x02\x01\0\0\0\0\0\0\x04\x03\0\0\0\0\0\0\x06\x05\0\0\0\0\0\0\x08\x07\0\0\0\0\0\0/l\0",
        b"S/c\0",
        b"m\x09\x04\x02\0\0\0/link\0",
        b"v\x8c\x04\x05\0\0\0C:/file\0",
        b"b\x08\x04\x02\0\0\0/dir\0",
        b"a\x08\x04\x0d\0\0\0/dir\0",
        b"A/d\0",
        b"D/g\0",
        b"U/h\0",
        b"-/x\0",
        b"W/e\0",
        b"w/i\0",
        b"y/y\0",
        b"u\x02\x01\0\0\0\0\0\0\x04\x03\0\0\0\0\0\0\x06\x05\0\0\0\0\0\0\x08\x07\0\0\0\0\0\0/u\0",
        b"V/v\0",
        b"K/f\0",
        b"EPATH\0",
        b"eKEY\0",
        b"Ninet\0",
        b"Qcc\0",
        b"P0.1.0\0/w\0/bin/ld\x002\0ld\0-o\0",
        b"X0.1.1\0/w\0/tmp/script\x000\0/bin/sh\0",
        b"F0.1.1\0",
        b"C0.1~7\0",
        b"G/t/7-\0",
        b"O/t/7-\0",
        b"-\0",
        b"Z",
    ];
    let start = |token, program, args: &[&'static [u8]], interpreter, replaced| {
        Event::Start(Start {
            token,
            dir: b"/w",
            program,
            args: args.to_vec(),
            interpreter,
            replaced,
        })
    };
    let bytes = record(0, &events);
    let record_of = |events: &[&[u8]]| record(0, events);
    let held = Held {
        index: 0x0102,
        size: 0x0304,
        changed: 0x0506,
        at: 0x0708,
    };
    assert_eq!(
        parse(&bytes),
        Some(Record {
            program: b"/bin/cc",
            events: vec![
                Event::Read(None, b"/a"),
                Event::Read(Some(held), b"/o"),
                Event::Listed(None, b"/b"),
                Event::Listed(Some(held), b"/l"),
                Event::Examined(b"/c"),
                Event::Metadata(Call::Lstat, Validation::Repeat, false, &[2, 0, 0, 0], b"/link"),
                Event::Metadata(Call::File, Validation::Compare, true, &[5, 0, 0, 0], b"C:/file"),
                Event::Metadata(Call::Stat, Validation::Before, false, &[2, 0, 0, 0], b"/dir"),
                Event::Metadata(Call::Stat, Validation::After, false, &[13, 0, 0, 0], b"/dir"),
                Event::Absent(b"/d"),
                Event::Denied(b"/g"),
                Event::Refused(b"/h"),
                Event::Written(b"/e", None),
                Event::Written(b"/i", Some(Made::Directory)),
                Event::Written(b"/y", Some(Made::Link)),
                Event::Updated(held, b"/u"),
                Event::RefusedWrite(b"/v"),
                Event::Linked(b"/f"),
                Event::Variable(b"PATH", false),
                Event::Variable(b"KEY", true),
                Event::Socket(b"inet"),
                Event::Searched(b"cc"),
                start(b"0.1.0", b"/bin/ld", &[b"ld", b"-o"], None, false),
                start(b"0.1.1", b"/tmp/script", &[], Some(&b"/bin/sh"[..]), true),
                Event::Failed(b"0.1.1"),
                Event::Took(b"0.1~7"),
                Event::Foreign(b"/t/7-"),
                Event::Observed(b"/t/7-"),
                Event::End,
            ],
            process: (7, 9),
            missed: false,
            unverified: true,
            refusal: None,
            unsampled: false,
            clock: false,
            entropy: false,
            environ: UNSEEN_ENVIRONMENT,
            loaded: false,
            unattributed: false,
            place: UNSEEN_PLACE,
        })
    );
    assert!(parse(&bytes).unwrap().ended());
    assert!(!parse(&record_of(&events[..events.len() - 1])).unwrap().ended());
    // An identity with no path, and one that ends in its last number.
    for cut in [33, 32] {
        assert_eq!(parse(&record_of(&[events[0], &events[2][..cut]])), None);
    }
    assert!(
        parse(&record_of(&[b"H0\0/bin/sh\0", b"X0.0\0/w\0/bin/cc\x000\0"]))
            .unwrap()
            .ended()
    );
}

/// Contract (module doc, the table of socket events): each number of a socket event is little-endian, an address is its
/// family, its port, its IP address in the order of the network, and the scope of family 6, and each tag names one call.
/// Catches a field read at a wrong offset or in the wrong byte order, a port read in the order of the network, a scope
/// that the reader drops, an accept read as a connect, and a receive read as a send. Oracle: the bytes by hand.
#[test]
fn a_record_reads_each_event_of_a_socket() {
    let events: [&[u8]; 10] = [
        b"H0\0/bin/t\0",
        b"I\x05\0\0\0\0\0\0\0",
        b"Y\x05\0\0\0\0\0\0\0",
        // Socket 6 at time 0x0102, from 127.0.0.1:8080 (0x1f90) to [::1]:443 (0x01bb) of scope 3.
        b"J\x06\0\0\0\0\0\0\0\x02\x01\0\0\0\0\0\0\x04\x90\x1f\x7f\0\0\x01\
          \x06\xbb\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x01\x03\0\0\0",
        // Socket 7 at time 0x0103, from 127.0.0.1:8080 to 127.0.0.1:50000 (0xc350).
        b"T\x07\0\0\0\0\0\0\0\x03\x01\0\0\0\0\0\0\x04\x90\x1f\x7f\0\0\x01\x04\x50\xc3\x7f\0\0\x01",
        // Socket 8 at the times 0x0104 to 0x0106, from 127.0.0.1:8080 to port 0, then with 127.0.0.1:50000.
        b"n\x08\0\0\0\0\0\0\0\x04\x01\0\0\0\0\0\0\x04\x90\x1f\x7f\0\0\x01\x04\0\0\x7f\0\0\x01",
        b"s\x08\0\0\0\0\0\0\0\x05\x01\0\0\0\0\0\0\x04\x90\x1f\x7f\0\0\x01\x04\x50\xc3\x7f\0\0\x01",
        b"t\x08\0\0\0\0\0\0\0\x06\x01\0\0\0\0\0\0\x04\x90\x1f\x7f\0\0\x01\x04\x50\xc3\x7f\0\0\x01",
        // Socket 6 at time 0x012c.
        b"B\x06\0\0\0\0\0\0\0\x2c\x01\0\0\0\0\0\0",
        // Process 0x0107, which started at 0x0109.
        b"M\x07\x01\0\0\x09\x01\0\0\0\0\0\0",
    ];
    let loopback = |port| SocketAddr::from(([127, 0, 0, 1], port));
    let datagram = |contact, time, port| {
        Event::Joined(Joined {
            contact,
            socket: 8,
            time,
            local: loopback(8080),
            remote: loopback(port),
        })
    };
    let bytes = record(0, &events);
    assert_eq!(
        parse(&bytes).map(|record| record.events),
        Some(vec![
            Event::Opened(5),
            Event::Listened(5),
            Event::Joined(Joined {
                contact: Contact::Connect,
                socket: 6,
                time: 0x0102,
                local: loopback(8080),
                remote: SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::LOCALHOST, 443, 0, 3)),
            }),
            Event::Joined(Joined {
                contact: Contact::Accept,
                socket: 7,
                time: 0x0103,
                local: loopback(8080),
                remote: loopback(50000),
            }),
            datagram(Contact::Bind, 0x0104, 0),
            datagram(Contact::Send, 0x0105, 50000),
            datagram(Contact::Receive, 0x0106, 50000),
            Event::Closed(6, 0x012c),
            Event::Peer(0x0107, 0x0109),
        ])
    );
}

/// Contract (module doc): a record misses an event when its flags say so, when a frame below its length has no word (a
/// page that the disk lost), or when a kill or an exit cut a call whose frame holds its event before the call. Such a
/// write counts as done, and no sample of its directory follows it. The frame of a lookup that a kill or an exit cut
/// holds no event, and the record stays whole: the process got no answer of the call. The frames after a cut frame
/// read. Catches a reader that takes a flagged record as whole, a reader that stops at a cut frame, a reader that takes
/// a cut write as a missed event or as no event, and a reader that takes a lookup of a thread that the exit of its
/// process cut as a missed event. Oracle: the bytes by hand.
#[test]
fn a_record_misses_an_event_by_its_flag_a_lost_page_or_a_cut_call_before_its_event() {
    let flagged = record(1, &[b"H0\0/bin/sh\0", b"Z"]);
    assert!(parse(&flagged).unwrap().missed);
    // The word of the frame of `event`, after the 24 bytes of the header and the 16 of the frame of `H`, is `word`.
    let with = |event: &[u8; 4], word: u32| {
        let mut bytes = record(0, &[b"H0\0/bin/sh\0", event, b"Z"]);
        bytes[40..44].copy_from_slice(&word.to_le_bytes());
        bytes
    };
    fn read(bytes: &[u8]) -> (bool, bool, Vec<Event<'_>>) {
        let record = parse(bytes).unwrap();
        (record.missed, record.unsampled, record.events)
    }
    let (pending, before) = (1 << 31, 1 << 30);
    let (lost, lookup) = (with(b"R/a\0", 0), with(b"R/a\0", 4 | pending));
    let (unnamed, write) = (
        with(b"-/a\0", 4 | pending | before),
        with(b"W/a\0", 4 | pending | before),
    );
    assert_eq!(read(&lost), (true, false, vec![]));
    assert_eq!(read(&lookup), (false, false, vec![Event::End]));
    assert_eq!(read(&unnamed), (true, false, vec![Event::End]));
    assert_eq!(
        read(&write),
        (false, true, vec![Event::Written(b"/a", None), Event::End])
    );
}

/// Contract (module doc): bit 1 of the flags says that the image read the realtime clock, and
/// bit 2 that it requested system entropy, each apart from the other and from a missed event. Bit 3 says that it
/// received metadata that no trace validates, and bit 4 that it changed a directory with no sample of it. Bit 7 says that
/// code that the image loaded later can have received metadata that no event marks. Bit 8 says that the image learned
/// where its checkout is, which each image of Windows does. Catches a flag read from a wrong bit, which reuses a test
/// that read the clock, or runs each test that did not, or reuses a compile whose proc macro read metadata. Oracle: the
/// bits by hand.
#[test]
fn a_record_says_whether_its_image_read_the_clock_or_requested_entropy() {
    let flags = |flags: u32| {
        let bytes = record(flags, &[b"H0\0/bin/sh\0", b"Z"]);
        let record = parse(&bytes).unwrap();
        (
            record.missed,
            record.clock,
            record.entropy,
            record.unverified,
            record.unsampled,
            record.unattributed,
            record.place,
        )
    };
    let place = cfg!(windows);
    assert_eq!(flags(0), (false, false, false, false, false, false, place));
    assert_eq!(flags(2), (false, true, false, false, false, false, place));
    assert_eq!(flags(4), (false, false, true, false, false, false, place));
    assert_eq!(flags(8), (false, false, false, true, false, false, place));
    assert_eq!(flags(16), (false, false, false, false, true, false, place));
    assert_eq!(flags(128), (false, false, false, false, false, true, place));
    assert_eq!(flags(256), (false, false, false, false, false, false, true));
    assert_eq!(flags(7), (true, true, true, false, false, false, place));
}

/// A build script can read all 24 bytes of a Windows file identity.
/// A truncated volume serial or file ID must never qualify its result for reuse.
/// The fixture supplies eight serial bytes and sixteen identity bytes. Each shorter payload fails.
#[test]
fn windows_file_id_requires_all_native_bytes() {
    let id = b"87654321abcdefghijklmnop";
    let path = b"C:/input.rs";
    let frame = |bytes: &[u8]| {
        let mut event = vec![b'm', 16, u8::try_from(bytes.len()).unwrap()];
        event.extend_from_slice(bytes);
        event.extend_from_slice(path);
        event.push(0);
        record(0, &[b"H0\0cl.exe\0", &event, b"Z"])
    };
    let valid = frame(id);
    assert!(matches!(parse(&valid).as_ref().map(|r| &r.events[..]),
        Some([Event::Metadata(call, Validation::Repeat, false, value, name), Event::End])
            if *call as u8 == 16 && *value == id && *name == path));
    for length in [8, 16, 20, 23] {
        assert_eq!(parse(&frame(&id[..length])), None);
    }
}

/// An unchanged Windows draft needs the complete native file ID and change time from the handle that rustc read.
/// The trace fields come from the literal event. A zero identity or a malformed path could validate the wrong
/// source.
#[test]
fn a_projected_draft_read_requires_the_full_identity_and_path() {
    let header = b"H0\0rustc\0".as_slice();
    let mut open = b"r87654321abcdefghijklmnop".to_vec();
    open.extend_from_slice(&(-10_i64).to_le_bytes());
    let receipt = |path: &[u8]| record(0, &[header, &[&*open, path].concat(), b"Z"]);
    let whole = receipt(b"C:/draft/util.rs\0");
    assert_eq!(
        parse(&whole).unwrap().events,
        [
            Event::Projected {
                volume: 0x3132_3334_3536_3738,
                id: *b"abcdefghijklmnop",
                changed: -10,
                path: "C:/draft/util.rs",
            },
            Event::End
        ]
    );
    let mut too_long = vec![b'x'; 4095];
    too_long.push(0);
    assert!(matches!(
        &parse(&receipt(&too_long)).unwrap().events[..],
        [Event::Projected { path, .. }, Event::End] if path.len() == 4095
    ));
    too_long.insert(0, b'x');
    for bad in [&b""[..], &b"\0"[..], &b"\xff\0"[..], &b"x\0y"[..], &too_long] {
        assert_eq!(parse(&receipt(bad)), None);
    }
    let mut zero = open;
    zero[9..25].fill(0);
    zero.extend_from_slice(b"C:/draft/util.rs\0");
    assert_eq!(parse(&record(0, &[header, &zero])), None);
}

/// Contract (module doc): a record that the tracer does not write does not read. Catches an accepted wrong magic word,
/// a flag that the tracer does not set, a length past the bytes, an ended frame that holds its event before its call, a
/// first event other than `H`, unknown tags, a sample that later code received, fields without a terminating NUL, a frame
/// with two events, nonnumeric counts, a socket event of another size, and an address of an unknown family. Oracle:
/// each case changes one part of a record by hand.
#[test]
fn a_record_that_the_tracer_does_not_write_does_not_read() {
    let header = b"H0\0/bin/sh\0".as_slice();
    let mut magic = record(0, &[header]);
    magic[0] = b'X';
    let mut long = record(0, &[header]);
    long[4] += 4;
    let mut before = record(0, &[header, b"R/a\0"]);
    before[40..44].copy_from_slice(&(4u32 | 1 << 30).to_le_bytes());
    for (case, bytes) in [
        ("a wrong magic word", magic),
        ("a length past the bytes", long),
        ("an ended frame that holds its event before its call", before),
        ("no header", record(0, &[b"R/a\0"])),
        ("a flag that the tracer does not set", record(1 << 9, &[header])),
        ("an unknown tag", record(0, &[header, b"T/a\0"])),
        (
            "an unknown metadata call",
            record(0, &[header, b"m\xff\x04\x02\0\0\0/a\0"]),
        ),
        (
            "a sample that later code received",
            record(0, &[header, b"b\x88\x04\x02\0\0\0/a\0"]),
        ),
        ("a cut metadata result", record(0, &[header, b"m\x08\x04\x02\0"])),
        ("a zero metadata error", record(0, &[header, b"m\x08\x04\0\0\0\0/a\0"])),
        ("an empty metadata path", record(0, &[header, b"m\x08\x04\x02\0\0\0\0"])),
        ("a cut field", record(0, &[header, b"R/a"])),
        ("two events in one frame", record(0, &[header, b"R/a\0R/b\0"])),
        (
            "a count that is no number",
            record(0, &[header, b"P0.0\0/w\0/bin/cc\0x\0"]),
        ),
        (
            "fewer arguments than the count",
            record(0, &[header, b"P0.0\0/w\0/bin/cc\x002\0cc\0"]),
        ),
        (
            "a relative interpreter",
            record(0, &[header, b"P0.0\0/w\0/tmp/a\x000\0sh\0"]),
        ),
        ("a short socket", record(0, &[header, b"I\x05\0\0\0\0\0\0"])),
        ("a long socket", record(0, &[header, b"Y\x05\0\0\0\0\0\0\0\0"])),
        ("a close with no time", record(0, &[header, b"B\x05\0\0\0\0\0\0\0"])),
        (
            "an address of family 5",
            record(
                0,
                &[
                    header,
                    b"J\x06\0\0\0\0\0\0\0\x02\x01\0\0\0\0\0\0\x05\x90\x1f\x7f\0\0\x01\x04\x50\xc3\x7f\0\0\x01",
                ],
            ),
        ),
        (
            "an address of family 6 with no scope",
            record(
                0,
                &[
                    header,
                    b"T\x06\0\0\0\0\0\0\0\x02\x01\0\0\0\0\0\0\x04\x90\x1f\x7f\0\0\x01\
                      \x06\xbb\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x01",
                ],
            ),
        ),
    ] {
        assert_eq!(parse(&bytes), None, "{case}");
    }
}

/// MSVC can receive several file names and their metadata in one directory query.
/// A partial name or an invalid entry offset must never qualify that page for reuse.
/// The fixture spells the two native entries and alignment bytes by hand.
#[test]
fn windows_directory_queries_retain_complete_ordered_entries() {
    let frame = |page: &[u8]| {
        let mut event = vec![b'm', 17];
        event.extend_from_slice(&u32::try_from(page.len()).unwrap().to_le_bytes());
        event.extend_from_slice(page);
        event.extend_from_slice(b"C:/include\0");
        record(0, &[b"H0\0cl.exe\0", &event, b"Z"])
    };
    // Class 78 has an 80-byte header. The first name occupies two bytes before six alignment bytes.
    let mut page = [0u8; 170];
    page[0] = 88;
    page[60] = 2;
    page[72] = 42;
    page[80] = b'z';
    page[148] = 2;
    page[160] = 43;
    page[168] = b'a';
    let bytes = frame(&page);
    assert!(matches!(
        parse(&bytes).as_ref().map(|record| record.events.as_slice()),
        Some([Event::Metadata(call, Validation::Repeat, false, value, b"C:/include"), Event::End])
            if *call as u8 == 17 && *value == page
    ));
    assert!(parse(&frame(&page[..169])).is_none());
    page[82] = 1;
    assert!(parse(&frame(&page)).is_none());
    page[82] = 0;
    page[0] = 80;
    assert!(parse(&frame(&page)).is_none());
}

/// A native metadata refusal identifies the call that prevented reuse. A truncated refusal cannot justify a cached build.
/// The event bytes supply the call, status, capacity, flags, and path.
#[test]
fn a_native_metadata_refusal_preserves_the_call_that_prevented_reuse() {
    let event = b"gD\x4e\0\0\0\x23\x01\0\xc0\x60\x02\0\0\x10\0\0\0C:/sdk\0";
    let bytes = record(0, &[b"H0\0cl.exe\0", event, b"Z"]);
    let decoded = parse(&bytes).unwrap();
    assert!(decoded.unverified && decoded.ended());
    let (query, path) = decoded.refusal.unwrap();
    assert_eq!(query.api, super::FileApi::NtQueryDirectoryFile);
    assert_eq!(
        (query.class, query.status, query.capacity, query.flags),
        (78, 0xc000_0123, 608, 16)
    );
    assert_eq!(path, b"C:/sdk");
    assert_eq!(parse(&record(0, &[b"H0\0cl.exe\0", event, event])), None);
    assert_eq!(parse(&record(0, &[b"H0\0cl.exe\0", &event[..15]])), None);
}

/// Windows reports the filesystem location in one byte. Dropping this reply makes MSVC rerun on unchanged headers.
/// The test writes the two one-byte replies by hand. Empty and two-byte replies fail.
#[test]
fn windows_remote_device_queries_keep_the_byte_read_by_the_compiler() {
    let frame = |value: &[u8]| {
        let mut event = vec![b'm', 19, u8::try_from(value.len()).unwrap()];
        event.extend_from_slice(value);
        event.extend_from_slice(b"C:/sdk\0");
        record(0, &[b"H0\0cl.exe\0", &event, b"Z"])
    };
    for value in [0, 1] {
        let bytes = frame(&[value]);
        assert!(matches!(
            parse(&bytes).as_ref().map(|record| record.events.as_slice()),
            Some([Event::Metadata(call, Validation::Repeat, false, field, b"C:/sdk"), Event::End])
                if *call as u8 == 19 && *field == [value]
        ));
    }
    assert_eq!(parse(&frame(&[])), None);
    assert_eq!(parse(&frame(&[1, 0])), None);
}

/// A Windows directory query keeps the whole 32-byte digest of the entries that it returned, with its path: the
/// directory and the search name. A cut digest must not read, or it could key a query by a part of its entries.
/// The fixture supplies all 32 digest bytes and the native search name.
#[test]
fn windows_directory_queries_keep_the_whole_digest_of_their_entries() {
    let frame = |value: &[u8]| {
        let mut event = vec![b'm', 20, u8::try_from(value.len()).unwrap()];
        event.extend_from_slice(value);
        event.extend_from_slice(b"C:/sdk/<.dll\0");
        record(0, &[b"H0\0MSBuild.exe\0", b"LC:/sdk\0", &event, b"Z"])
    };
    let digest: Vec<u8> = (1..=33).collect();
    let bytes = frame(&digest[..32]);
    assert!(matches!(
        parse(&bytes).as_ref().map(|record| record.events.as_slice()),
        Some([
            Event::Listed(None, b"C:/sdk"),
            Event::Metadata(Call::Listing, Validation::Repeat, false, value, b"C:/sdk/<.dll"),
            Event::End,
        ]) if *value == &digest[..32]
    ));
    for length in [16, 31, 33] {
        assert_eq!(parse(&frame(&digest[..length])), None);
    }
}
