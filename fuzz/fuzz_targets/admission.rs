//! Admission messages: accepted bytes are canonical, and generated valid messages read unchanged.

#![no_main]

use subrosa::{
    digest::B3,
    format::admission::{
        Class, Demand, Ledger, Measure, Message, Sample, Unit, Wait, Work, available, cgroup, ledger, read, write,
    },
};

fn run(data: &[u8]) {
    let _ = ledger(data);
    let _ = available(data);
    let _ = subrosa::format::admission::inactive_file(data);
    let _ = cgroup(data);
    let _ = subrosa::format::admission::process(data);
    let _ = subrosa::format::admission::footprint(data);
    if let Ok(name) = std::str::from_utf8(data) {
        let _ = subrosa::format::io_stat::read(name);
        let _ = subrosa::format::admission::delegation_name(name);
        assert!(!subrosa::format::admission::delegation_name(&format!("../{name}")));
    }
    if let Some((root, files)) = subrosa::format::admission::flush_read(data) {
        assert_eq!(
            subrosa::format::admission::flush_write(&root, &files).as_deref(),
            Some(data)
        );
    }
    if let Some((process, command, dir)) = subrosa::format::admission::holder_read(data) {
        assert_eq!(
            subrosa::format::admission::holder_write(process, &command, &dir).as_deref(),
            Some(data)
        );
    }
    if let Some(message) = read(data) {
        assert_eq!(write(&message).as_deref(), Some(data));
    }
    let byte = |at| data.get(at).copied().unwrap_or(0);
    assert!(subrosa::format::admission::delegation_name(&format!(
        "jobserver-0-{:x}-{:x}-{:x}",
        byte(0),
        byte(1),
        byte(2)
    )));
    let id = u64::from(byte(1));
    let sample = Sample {
        unit: Unit {
            key: B3::of(data),
            work: match byte(4) % 6 {
                0 => Work::Check,
                1 => Work::Compile,
                2 => Work::Link,
                3 => Work::Script,
                4 => Work::Test,
                _ => Work::Doc,
            },
        },
        peak: u64::from(byte(2)) * 1024 * 1024,
        measure: match byte(3) % 6 {
            0 => Measure::Unknown,
            1 => Measure::ResidentSample,
            2 => Measure::ResidentKernel,
            3 => Measure::CommittedKernel,
            4 => Measure::FootprintKernel,
            _ => Measure::ChargedKernel,
        },
    };
    let mut header = [0; 64];
    header[..8].copy_from_slice(b"sr-ledg3");
    header[8..16].copy_from_slice(&(sample.peak + 1).to_le_bytes());
    header[16..24].copy_from_slice(&(u64::from(byte(2)) + 1).to_le_bytes());
    header[24..32].copy_from_slice(&u64::from(byte(3)).to_le_bytes());
    assert_eq!(
        ledger(&header),
        Some(Ledger {
            memory: sample.peak + 1,
            cores: u16::from(byte(2)) + 1,
            rows: u16::from(byte(3)),
        })
    );
    let proc = format!("MemAvailable: {} kB\n", sample.peak);
    assert_eq!(available(proc.as_bytes()), Some(sample.peak * 1024));
    let message = match byte(0) % 27 {
        0 => Message::Hello(u32::from(byte(2)), u32::from(byte(3)), byte(4) % 2 == 0),
        1 => Message::Welcome(u16::from(byte(2)) + 1, sample.peak, u32::from(byte(3))),
        2 => Message::Ask(
            id,
            Demand {
                cores: if sample.unit.work == Work::Test && byte(5) % 3 != 2 && byte(6) % 2 == 0 {
                    0
                } else {
                    u16::from(byte(2)) + 1
                },
                memory: sample.peak,
                priority: u64::from(byte(4)) * 1000,
                class: match byte(5) % 3 {
                    0 => Class::Ordinary,
                    1 => Class::Interactive,
                    _ => Class::Exclusive,
                },
                unit: (byte(6) % 2 == 0).then_some(sample.unit),
            },
        ),
        3 => Message::Granted(id, (0..u16::from(byte(2)) + 1).collect(), sample.peak),
        4 => Message::Returned(id),
        5 => Message::Cancelled(id),
        6 => Message::Waiting(
            id,
            subrosa::format::admission::Decision {
                reason: match byte(2) % 4 {
                    0 => Wait::Cpu,
                    1 => Wait::Memory,
                    2 => Wait::Pressure,
                    _ => Wait::Exclusive,
                },
                requested: sample.peak + 1,
                available: sample.peak.min(id),
            },
        ),
        7 => Message::Failed(id, String::from_utf8_lossy(&data[..data.len().min(1000)]).into_owned()),
        8 => Message::Observed(sample),
        9 => Message::History(vec![sample; usize::from(byte(2))]),
        10 => Message::Flush(id, data[..data.len().min(4096)].to_vec(), [sample.peak, id]),
        11 => Message::Adopted(id),
        12 => Message::Try(
            id,
            Demand {
                cores: 1,
                memory: 0,
                priority: 0,
                class: Class::Ordinary,
                unit: None,
            },
        ),
        13 => Message::Unavailable(id),
        14 => Message::Listen,
        15 => Message::Spare,
        16 => Message::Recall,
        17 => Message::Delegation(
            byte(1) % 2 == 0,
            format!("jobserver-0-{:x}-{:x}-{:x}", byte(2), byte(3), byte(4)),
        ),
        18 => Message::Custody(
            u32::from(byte(1)) + 1,
            0,
            format!("jobserver-0-{:x}-{:x}-{:x}", byte(2), byte(3), byte(4)),
        ),
        19 => Message::Custody(u32::from(byte(1)) + 1, id + 1, String::new()),
        20 => Message::Quiesce(id),
        21 => Message::CustodyExclusive(id),
        22 => Message::Caller(sample.unit.key),
        23 => Message::Worker(sample.unit.key),
        24 => Message::Need(sample.unit.key),
        25 => Message::Hold(sample.unit.key),
        _ => Message::Release(sample.unit.key),
    };
    let bytes = write(&message).expect("generated fields fit the protocol bounds");
    assert_eq!(read(&bytes), Some(message));
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
