//! The pin of the admission wire.

/// Contract: each process of one admission namespace uses one wire, so a command never reaches a service of another
/// build whose wire differs ([`super::WIRE`]). Catches a change of the wire that keeps its version: a command of the new
/// build then reaches the service of the old one, which waits ten minutes for its next client, and fails or misreads its
/// messages. Oracle: the digest of the code of each source of the wire ([`crate::code::digest`]), which a person pins
/// with the version.
#[test]
fn the_admission_wire_version_pins_its_sources() {
    const PINNED: (u32, &str) = (24, "b491784ff42645a5aaf77cc9972fcd748e13058570542368d44ce4e5d13d522c");
    let sources = [
        include_str!("../../../format/admission.rs"),
        include_str!("../machine.rs"),
        include_str!("bank.rs"),
        include_str!("client.rs"),
        include_str!("coordinator.rs"),
        include_str!("custody.rs"),
        include_str!("delegation.rs"),
        include_str!("server.rs"),
        include_str!("server/flush.rs"),
        include_str!("unix.rs"),
        include_str!("windows.rs"),
    ];
    let digest = crate::code::digest(&sources).hex();
    assert_eq!(
        (super::WIRE, digest.digits(64)),
        PINNED,
        "the code of the admission wire changed: raise `WIRE` and pin this digest"
    );
}

/// SR5029 times each reason from its first waiting request. The last departure ends that interval.
/// A memory wait that follows a CPU wait must get its own five seconds.
#[test]
fn a_new_wait_reason_starts_its_own_clock() {
    use crate::format::admission::Wait::{Cpu, Memory};
    use std::time::{Duration, Instant};
    let start = Instant::now();
    let next = start + Duration::from_secs(5);
    let cpu = crate::format::admission::Decision {
        reason: Cpu,
        requested: 4,
        available: 7,
    };
    let memory = crate::format::admission::Decision {
        reason: Memory,
        requested: 11,
        available: 7,
    };
    let other = crate::format::admission::Decision { available: 9, ..memory };
    let mut waits = super::Waits::default();
    waits.change((1, 1), None, Some(cpu), start);
    waits.change((1, 1), Some(Cpu), Some(memory), next);
    waits.change((2, 1), None, Some(other), next + Duration::from_secs(1));
    assert_eq!(waits.reasons[Cpu.index()], None);
    assert_eq!(waits.reasons[Memory.index()], Some((2, next)));
    waits.change((1, 1), Some(Memory), None, next + Duration::from_secs(2));
    assert_eq!(waits.reasons[Memory.index()], Some((1, next)));
    assert_eq!(waits.memory.into_iter().collect::<Vec<_>>(), [((2, 1), other)]);
}
