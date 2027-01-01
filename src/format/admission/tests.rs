use super::*;

/// Contract: delegation names contain one bounded four-part hexadecimal ID.
/// Catches accepting paths, empty ID parts, suffixes, and excessive names. Oracle: the written private-name grammar.
#[test]
fn a_delegation_name_never_selects_another_directory() {
    for name in ["jobserver-0-1-2-0", "jobserver-0123456789abcdef-ff-a-10"] {
        assert!(delegation_name(name), "{name}");
    }
    for name in [
        "",
        "jobserver-",
        "../jobserver-0-1-2-0",
        "jobserver-0-1-2-0/a",
        "jobserver-0-1-2-0\\a",
        "jobserver-0--2-0",
        "jobserver-0-1-2",
        "jobserver-0-1-2-0-1",
        "jobserver-0-1-2-0.frame",
        "jobserver-0-g-2-0",
    ] {
        assert!(!delegation_name(name), "{name}");
    }
    assert!(!delegation_name(&format!("jobserver-{}-1-2-0", "a".repeat(129))));
}

/// Contract: the shared ledger has a fixed ABI, bounded CPU count, and zero reserved words.
/// Catches native-endian fields, a changed offset, accepted reserved data, and truncated mappings.
/// Oracle: 64 bytes with `sr-ledg3`, 128 little-endian memory bytes, two CPU slots, seven native rows, five root rows, then
/// zeros.
#[test]
fn a_ledger_header_names_one_bounded_layout() {
    let mut bytes = [0; 64];
    bytes[..8].copy_from_slice(b"sr-ledg3");
    bytes[8] = 128;
    bytes[16] = 2;
    bytes[24] = 7;
    bytes[32] = 5;
    assert_eq!(
        ledger(&bytes),
        Some(Ledger {
            memory: 128,
            cores: 2,
            rows: 7
        })
    );
    let mut oversized = bytes;
    oversized[24..32].copy_from_slice(&4097u64.to_le_bytes());
    assert_eq!(ledger(&oversized), None);
    let mut old = bytes;
    old[..8].copy_from_slice(b"sr-ledg2");
    assert_eq!(ledger(&old), None);
    for end in 0..64 {
        assert_eq!(ledger(&bytes[..end]), None);
    }
    for offset in 40..64 {
        let mut changed = bytes;
        changed[offset] = 1;
        assert_eq!(ledger(&changed), None, "reserved byte {offset}");
    }
    bytes[16..24].copy_from_slice(&4097u64.to_le_bytes());
    assert_eq!(ledger(&bytes), None);
}

/// Contract: Linux availability uses KiB in MemAvailable and bytes in inactive_file.
/// Catches treating KiB as bytes, accepting duplicate fields, and integer overflow that admits excess memory.
/// Oracle: 128 KiB is 131072 bytes. Other proc fields do not change it.
#[test]
fn linux_memory_availability_keeps_its_units() {
    assert_eq!(
        available(b"MemTotal: 999 kB\nMemAvailable:   128 kB\nMemFree: 7 kB\n"),
        Some(131072)
    );
    for input in [
        &b"MemAvailable: 128 kB\nMemAvailable: 1 kB\n"[..],
        &b"MemAvailable: 128 MB\n"[..],
        &b"MemAvailable: -1 kB\n"[..],
        &b"MemAvailable: 1z kB\n"[..],
        &b"MemAvailable: 18446744073709551615 kB\n"[..],
        &b"MemAvailable: 18446744073709551616 kB\n"[..],
        &b"MemAvailable: 1 kB extra\n"[..],
        &b"MemFree: 128 kB\n"[..],
    ] {
        assert_eq!(available(input), None, "{input:?}");
    }
    assert_eq!(
        inactive_file(b"anon 512\ninactive_file 128\nactive_file 64\n"),
        Some(128)
    );
    for input in [
        &b"inactive_file 1\ninactive_file 2\n"[..],
        &b"inactive_file -1\n"[..],
        &b"inactive_file +1\n"[..],
        &b"inactive_file 18446744073709551616\n"[..],
        &b"inactive_file 1 extra\n"[..],
        &b"inactive_file \n"[..],
        &b"active_file 128\n"[..],
    ] {
        assert_eq!(inactive_file(input), None, "{input:?}");
    }
}

/// Linux omits the byte counters of an idle device. Such a device must not hide traffic on other devices.
/// A partial or invalid pair must keep the measurement unknown.
#[test]
fn an_idle_device_keeps_the_io_totals_of_the_group() {
    use crate::format::io_stat::read as io_bytes;

    let devices = "8:0 rbytes=4096 wbytes=8192 rios=1 wios=2\n8:16 \n8:32 wbytes=512 rbytes=0\n";
    assert_eq!(io_bytes(devices), Some([4096, 8704]));
    assert_eq!(io_bytes("8:0  cost.usage=0\n"), Some([0, 0]));
    for invalid in [
        "8:0 rbytes=1",
        "8:0 wbytes=1 rbytes=bad",
        "8:0 rbytes=1 wbytes=0 wbytes=1",
        "8:0 rbytes=18446744073709551615 wbytes=2\n8:1 rbytes=1 wbytes=0",
        "invalid",
    ] {
        assert_eq!(io_bytes(invalid), None, "{invalid:?}");
    }
}

/// Contract: Linux limits and OOM evidence use the current v2 controller, never a relative path.
/// Catches host-root substitution, duplicate v2 records, and parent traversal. Oracle: literal proc records.
#[test]
fn a_linux_controller_has_one_absolute_path() {
    assert_eq!(
        cgroup(b"2:cpu:/legacy\n0::/user.slice/job\n"),
        Some(&b"/user.slice/job"[..])
    );
    assert_eq!(cgroup(b"0::/\n"), Some(&b"/"[..]));
    for bytes in [
        &b"0::relative\n"[..],
        &b"0::/a/../b\n"[..],
        &b"0::/a/.\n"[..],
        &b"0::/a//b\n"[..],
        &b"0::/a/\n"[..],
        &b"0::/a\n0::/b\n"[..],
        &b"0::/a\0b\n"[..],
        &b"2:memory:/legacy\n"[..],
    ] {
        assert_eq!(cgroup(bytes), None);
    }
}

/// Contract: Linux tree sampling uses the state and the process group from `stat`, and the kill
/// at the end of the linger its start time. Catches spaces or parentheses in the command shifting a field. Oracle: field
/// 3 is `S`, field 5 is group 9, and field 22 is the start at tick 555.
#[test]
fn linux_process_names_cannot_shift_a_field() {
    let stat = b"42 (a ) command) S 7 9 11 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 555 0 123 0\n";
    assert_eq!(process(stat), Some((b'S', 9, 555)));
    assert_eq!(process(b"42 (cut) S 7 9"), None);
    assert_eq!(process(b"42 no command"), None);
}

/// Contract: the Linux footprint of a process is `RssAnon + RssShmem + VmSwap` of its `status`, in
/// bytes. Catches a sum of `VmRSS` or `RssFile`, which count clean file pages, and a missing field read as zero.
/// Oracle: (3 + 5 + 7) KiB is 15360 bytes.
#[test]
fn a_linux_footprint_leaves_out_file_pages() {
    let status = b"Name:\tcc\nVmRSS:\t    1008 kB\nRssAnon:\t       3 kB\nRssFile:\t    1000 kB\n\
        RssShmem:\t       5 kB\nVmSwap:\t       7 kB\n";
    assert_eq!(footprint(status), Some(15360));
    assert_eq!(footprint(b"RssAnon:\t3 kB\nRssShmem:\t5 kB\n"), None);
}

/// Contract: a flush manifest retains the root and each native path in one canonical record.
/// Catches a lost root, path-list field changes, and accepted trailing bytes. Oracle: state-encoded paths by hand.
#[test]
fn a_flush_manifest_keeps_its_root_and_files() {
    let bytes = b"sr-flush\x01\x02/s\x02\x04/s/a\x04/s/b";
    let mut files = crate::sys::fs::Paths::default();
    files.push(std::path::Path::new("/s/a"));
    files.push(std::path::Path::new("/s/b"));
    assert_eq!(
        flush_write(std::path::Path::new("/s"), &files).as_deref(),
        Some(&bytes[..])
    );
    assert_eq!(flush_read(bytes), Some((std::path::PathBuf::from("/s"), files)));
    assert_eq!(flush_read(&[&bytes[..], &[0]].concat()), None);
    assert_eq!(flush_read(&bytes[..bytes.len() - 1]), None);
}

/// Contract: a holder record keeps the process, the command, and the directory of a root in one canonical
/// record. Catches swapped fields, a lost directory, accepted trailing bytes, and a record past its bound. Oracle:
/// state-encoded fields by hand. The integer 300 encodes as `ac 02`.
#[test]
fn a_holder_record_keeps_its_process_command_and_directory() {
    let bytes = b"sr-holder\x01\xac\x02\x08sr build\x02/w";
    let dir = std::path::Path::new("/w");
    assert_eq!(holder_write(300, "sr build", dir).as_deref(), Some(&bytes[..]));
    assert_eq!(
        holder_read(bytes),
        Some((300, "sr build".to_owned(), dir.to_path_buf()))
    );
    assert_eq!(holder_read(&[&bytes[..], &[0]].concat()), None);
    assert_eq!(holder_read(&bytes[..bytes.len() - 1]), None);
    assert_eq!(holder_write(300, &"x".repeat(MAX_HOLDER_BYTES), dir), None);
}

/// Contract: messages have one bounded encoding with fixed tags and state integers.
/// Catches swapped fields, overlong integers, unknown tags, duplicate slots, and ignored trailing bytes.
/// Oracle: version-1 bytes written by hand. The integers 128 and 300 encode as `80 01` and `ac 02`.
#[test]
fn admission_messages_have_one_bounded_encoding() {
    let memory_only = [&b"sr-admit\x01\x02\x07\x00\x00\x00\x00\x01"[..], &[0; 32], &[4]].concat();
    let exclusive_memory = [&b"sr-admit\x01\x02\x07\x00\x00\x00\x02\x01"[..], &[0; 32], &[4]].concat();
    let compile_without_cpu = [&b"sr-admit\x01\x02\x07\x00\x00\x00\x00\x01"[..], &[0; 32], &[1]].concat();
    let action = Choice {
        unit: Unit {
            key: B3::from_bytes([1; 32]),
            work: Work::Compile,
        },
        memory: 64,
        priority: 300,
    };
    let entry = [&[1; 32][..], &[1, 64, 0xac, 2]].concat();
    let offer = [&b"sr-admit\x01\x15\x07\x01"[..], &entry].concat();
    let reviewed = [&b"sr-admit\x01\x17\x07"[..], &entry, &[0]].concat();
    let choice = [&b"sr-admit\x01\x16\x07\x02\x40"[..], &entry].concat();
    let cases = [
        (reviewed.as_slice(), Message::Offered(7, action, vec![])),
        (offer.as_slice(), Message::Offer(7, vec![action])),
        (choice.as_slice(), Message::Selected(7, 2, 64, action)),
        (
            memory_only.as_slice(),
            Message::Ask(
                7,
                Demand {
                    cores: 0,
                    memory: 0,
                    priority: 0,
                    class: Class::Ordinary,
                    unit: Some(Unit {
                        key: B3::from_bytes([0; 32]),
                        work: Work::Test,
                    }),
                },
            ),
        ),
        (&b"sr-admit\x01\x00\x2a\x00\x01"[..], Message::Hello(42, 0, true)),
        (&b"sr-admit\x01\x01\x02\x80\x01\x2a"[..], Message::Welcome(2, 128, 42)),
        (
            &b"sr-admit\x01\x02\x07\x02\x80\x01\xac\x02\x01\x00"[..],
            Message::Ask(
                7,
                Demand {
                    cores: 2,
                    memory: 128,
                    priority: 300,
                    class: Class::Interactive,
                    unit: None,
                },
            ),
        ),
        (
            &b"sr-admit\x01\x03\x07\x02\x00\x02\x80\x01"[..],
            Message::Granted(7, vec![0, 2], 128),
        ),
        (&b"sr-admit\x01\x04\x07"[..], Message::Returned(7)),
        (&b"sr-admit\x01\x05\x07"[..], Message::Cancelled(7)),
        (
            &b"sr-admit\x01\x06\x07\x01\x7f\x09"[..],
            Message::Waiting(
                7,
                Decision {
                    reason: Wait::Memory,
                    requested: 127,
                    available: 9,
                },
            ),
        ),
        (
            &b"sr-admit\x01\x07\x07\x04full"[..],
            Message::Failed(7, "full".to_owned()),
        ),
        (&b"sr-admit\x01\x09\x00"[..], Message::History(Vec::new())),
        (
            &b"sr-admit\x01\x0a\x07\x02/a\x01\x02"[..],
            Message::Flush(7, b"/a".to_vec(), [1, 2]),
        ),
        (&b"sr-admit\x01\x0b\x07"[..], Message::Adopted(7)),
        (
            &b"sr-admit\x01\x0c\x07\x01\x00\x00\x00\x00"[..],
            Message::Try(
                7,
                Demand {
                    cores: 1,
                    memory: 0,
                    priority: 0,
                    class: Class::Ordinary,
                    unit: None,
                },
            ),
        ),
        (&b"sr-admit\x01\x0d\x07"[..], Message::Unavailable(7)),
        (&b"sr-admit\x01\x0e"[..], Message::Listen),
        (&b"sr-admit\x01\x0f"[..], Message::Spare),
        (&b"sr-admit\x01\x10"[..], Message::Recall),
        (
            &b"sr-admit\x01\x11\x00\x11jobserver-0-1-2-0"[..],
            Message::Delegation(false, "jobserver-0-1-2-0".to_owned()),
        ),
        (
            &b"sr-admit\x01\x11\x01\x11jobserver-0-1-2-0"[..],
            Message::Delegation(true, "jobserver-0-1-2-0".to_owned()),
        ),
        (
            &b"sr-admit\x01\x12\x2a\x00\x11jobserver-0-1-2-0"[..],
            Message::Custody(42, 0, "jobserver-0-1-2-0".to_owned()),
        ),
        (
            &b"sr-admit\x01\x12\x2a\xac\x02\x00"[..],
            Message::Custody(42, 300, String::new()),
        ),
        (&b"sr-admit\x01\x13\x07"[..], Message::Quiesce(7)),
        (&b"sr-admit\x01\x14\x07"[..], Message::CustodyExclusive(7)),
    ];
    for (bytes, message) in cases {
        assert_eq!(write(&message).as_deref(), Some(bytes));
        assert_eq!(read(bytes), Some(message));
        for end in 0..bytes.len() {
            assert_eq!(read(&bytes[..end]), None, "prefix {end}: {bytes:?}");
        }
        let mut trailing = bytes.to_vec();
        trailing.push(0);
        assert_eq!(read(&trailing), None);
    }
    for bytes in [
        &b"sr-admit\x01\x15\x07\x00"[..],
        &b"sr-admit\x01\x15\x07\x41"[..],
        exclusive_memory.as_slice(),
        compile_without_cpu.as_slice(),
        &b"sr-admit\x02\x04\x07"[..],
        &b"sr-admit\x01\x12"[..],
        &b"sr-admit\x01\x15"[..],
        &b"sr-admit\x01\x11\x00\x01a"[..],
        &b"sr-admit\x01\x12\x00\x00\x11jobserver-0-1-2-0"[..],
        &b"sr-admit\x01\x12\x2a\x00\x00"[..],
        &b"sr-admit\x01\x12\x2a\x01\x11jobserver-0-1-2-0"[..],
        &b"sr-admit\x01\x11\x02"[..],
        &b"sr-admit\x01\x04\x87\x00"[..],
        &b"sr-admit\x01\x01\x00\x01\x01"[..],
        &b"sr-admit\x01\x03\x07\x02\x02\x02\x00"[..],
        &b"sr-admit\x01\x03\x07\x02\x02\x00\x00"[..],
        &b"sr-admit\x01\x03\x07\x01\x80\x20\x00"[..],
        &b"sr-admit\x01\x06\x07\x04"[..],
        &b"sr-admit\x01\x06\x07\x01\x08\x08"[..],
        &b"sr-admit\x01\x09\x81\x04"[..],
    ] {
        assert_eq!(read(bytes), None, "{bytes:?}");
    }
    assert_eq!(write(&Message::Failed(7, "a".repeat(4097))), None);
    assert_eq!(read(&vec![0; MAX_BYTES + 1]), None);

    let sample = Sample {
        unit: Unit {
            key: B3::from_bytes([0; 32]),
            work: Work::Doc,
        },
        peak: 128,
        measure: Measure::CommittedKernel,
    };
    // The key, the kind of work, the peak, and the measure. No kind of work has the tag 6.
    let observed = |work: u8| {
        let mut bytes = b"sr-admit\x01\x08".to_vec();
        bytes.extend([0; 32]);
        bytes.extend([work, 0x80, 1, 3]);
        bytes
    };
    assert_eq!(read(&observed(5)), Some(Message::Observed(sample)));
    assert_eq!(write(&Message::Observed(sample)), Some(observed(5)));
    assert_eq!(read(&observed(6)), None);
}
