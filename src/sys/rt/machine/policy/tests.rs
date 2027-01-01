use super::*;
use crate::{
    digest::B3,
    format::admission::{Unit, Work},
};

fn reasons(policy: &Policy, room: &Room, pressure: bool) -> Vec<(Key, Wait)> {
    policy
        .waits(room, pressure)
        .map(|(key, decision)| (key, decision.reason))
        .collect()
}

fn key(request: u64) -> Key {
    Key { client: 1, request }
}
fn demand(class: Class, priority: u64, memory: u64) -> Demand {
    Demand {
        class,
        priority,
        memory,
        cores: 1,
        unit: None,
    }
}
fn room(host: u64) -> Room {
    Room {
        host,
        limits: Vec::new(),
    }
}
fn take(policy: &mut Policy, free: u64) -> (u64, Vec<u16>, u64) {
    let grant = policy
        .next(&room(free), false)
        .expect("the contract permits the next grant");
    let result = (grant.key.request, grant.slots.clone(), grant.memory);
    policy.start(&grant);
    result
}

/// Contract: four interactive grants precede an eligible ordinary request at most.
/// Eight later grants bound a low-priority wait. Catches unlimited preference and starvation by critical path.
/// Oracle: the literal grant order follows those two bounds, with one CPU slot returned after each grant.
#[test]
fn preference_and_critical_paths_have_a_starvation_bound() {
    let mut policy = Policy::new(1, Vec::new(), 1000);
    policy.ask(key(1), demand(Class::Ordinary, 1, 0), Vec::new()).unwrap();
    for request in 2..=6 {
        policy
            .ask(key(request), demand(Class::Interactive, 100, 0), Vec::new())
            .unwrap();
    }
    let mut order = Vec::new();
    for _ in 0..6 {
        let (request, slots, memory) = take(&mut policy, 1000);
        assert_eq!((slots, memory), (vec![0], 0));
        order.push(request);
        assert_eq!(policy.release(key(request)), vec![0]);
    }
    assert_eq!(order, [2, 3, 4, 5, 1, 6]);
    policy.ask(key(10), demand(Class::Ordinary, 1, 0), Vec::new()).unwrap();
    let mut order = Vec::new();
    for request in 11..=19 {
        policy
            .ask(key(request), demand(Class::Ordinary, 100, 0), Vec::new())
            .unwrap();
        let (selected, _, _) = take(&mut policy, 1000);
        order.push(selected);
        policy.release(key(selected));
    }
    assert_eq!(order, [11, 12, 13, 14, 15, 16, 17, 18, 10]);
    let mut policy = Policy::new(1, Vec::new(), 1000);
    for request in 1..=2 {
        policy
            .ask(key(request), demand(Class::Interactive, 1, 0), Vec::new())
            .unwrap();
    }
    let mut order = Vec::new();
    for request in 10..=27 {
        policy
            .ask(key(request), demand(Class::Interactive, 100, 0), Vec::new())
            .unwrap();
        let (selected, _, _) = take(&mut policy, 1000);
        order.push(selected);
        policy.release(key(selected));
    }
    assert_eq!(
        order,
        [10, 11, 12, 13, 14, 15, 16, 17, 1, 18, 19, 20, 21, 22, 23, 24, 25, 2]
    );
}

/// Contract: foreign slots, retained bytes, host pressure, exclusivity, and the enforced limit of the root
/// that asks constrain the same queue. Catches granting an occupied slot, ignoring pressure, starting ordinary work
/// beside a benchmark, or a demand past the capacity of its root. Oracle: two slots, one foreign lease, and literal
/// 128/256-byte demands and grants.
#[test]
fn native_leases_and_memory_constrain_exclusive_work() {
    let mut policy = Policy::new(2, Vec::new(), 256);
    policy.hold(0, Resource::Cpu);
    policy
        .ask(key(1), demand(Class::Ordinary, 10, 128), Vec::new())
        .unwrap();
    policy
        .ask(key(2), demand(Class::Exclusive, 20, 256), Vec::new())
        .unwrap();
    assert_eq!(
        policy.waits(&room(64), false).next(),
        Some((
            key(1),
            Decision {
                reason: Wait::Memory,
                requested: 128,
                available: 64
            }
        ))
    );
    assert_eq!(
        reasons(&policy, &room(64), false),
        [(key(1), Wait::Memory), (key(2), Wait::Exclusive)]
    );
    assert!(policy.next(&room(256), true).is_none());
    assert_eq!(take(&mut policy, 128), (1, vec![1], 128));
    assert!(policy.next(&room(256), false).is_none());
    assert_eq!(policy.release(key(1)), [1]);
    policy.freed(0);
    assert_eq!(take(&mut policy, 256), (2, vec![0, 1], 256));
    policy.ask(key(3), demand(Class::Ordinary, 100, 0), Vec::new()).unwrap();
    assert_eq!(reasons(&policy, &room(256), false), [(key(3), Wait::Exclusive)]);
    assert!(policy.next(&room(256), false).is_none());
    assert_eq!(policy.release(key(2)), [0, 1]);
    assert_eq!(take(&mut policy, 256), (3, vec![0], 0));
    assert_eq!(policy.release(key(3)), [0]);
    assert_eq!(
        policy.ask(key(4), demand(Class::Ordinary, 0, 257), Vec::new()),
        Err("the memory estimate exceeds the complete action capacity")
    );
    assert_eq!(policy.keys(1), Vec::new());
    // A root of an enforced limit of 170 bytes has a capacity of 128 bytes: the limit less its reserve of 42.
    assert_eq!(
        policy.ask(
            key(5),
            demand(Class::Ordinary, 0, 129),
            vec![Limit { id: 1, bytes: 170 }]
        ),
        Err("the memory estimate exceeds the complete action capacity")
    );
    policy
        .ask(
            key(6),
            demand(Class::Ordinary, 0, 128),
            vec![Limit { id: 1, bytes: 170 }],
        )
        .unwrap();
}

/// Contract: a known unit of work takes its latest positive peak plus 25 percent, rounded to 8 MiB. A unit with no
/// sample takes 512 MiB plus 25 percent, whatever the other units took: the peak of one unit says nothing of another.
/// Another kind of work on one unit is another unit of work. Catches an unseen unit that takes the heaviest sample of
/// the others: a cold build of Bevy then reserved 3.6 GiB for each compile after one of 2.9 GiB, and ran two compiles
/// at a time on a host of 16 GB. Catches zero samples, a check that takes the peak of a compile, and incorrect
/// rounding. Oracle: hand-derived byte counts.
#[test]
fn an_estimate_is_the_peak_of_its_own_unit_or_the_default() {
    const MIB: u64 = 1024 * 1024;
    let unit = |id, work| Unit {
        key: B3::from_bytes([id; 32]),
        work,
    };
    let mut policy = Policy::new(1, Vec::new(), 4096 * MIB);
    for (id, peak, measure) in [
        (1, 100 * MIB, Measure::ResidentSample),
        (2, 2000 * MIB, Measure::CommittedKernel),
        (1, 0, Measure::ResidentSample),
    ] {
        policy.observe(Sample {
            unit: unit(id, Work::Compile),
            peak,
            measure,
        });
    }
    for (request, (unit, memory)) in [
        (unit(1, Work::Compile), 128 * MIB),
        (unit(2, Work::Compile), 2504 * MIB),
        (unit(3, Work::Compile), 640 * MIB),
        (unit(2, Work::Check), 640 * MIB),
    ]
    .into_iter()
    .enumerate()
    {
        let request = request as u64;
        let ask = Demand {
            unit: Some(unit),
            ..demand(Class::Ordinary, 0, 0)
        };
        policy.ask(key(request), ask, Vec::new()).unwrap();
        assert_eq!(take(&mut policy, 4096 * MIB), (request, vec![0], memory));
        policy.release(key(request));
    }
}

/// Cold links share the machine's memory budget. An empty history used to admit a burst with too little memory.
/// Each link reads 4 GiB of libraries. Its first estimate adds 512 MiB for the compiler and 25 percent for growth.
/// Seven 5,760 MiB grants fit in 44 GiB. The eighth waits for memory while 25 CPU slots remain free.
#[test]
fn cold_links_wait_for_memory_while_cpu_slots_are_free() {
    const MIB: u64 = 1024 * 1024;
    let mut free = 44 * 1024 * MIB;
    let mut policy = Policy::new(32, Vec::new(), free);
    for request in 1..=8u8 {
        let unit = Unit {
            key: B3::from_bytes([request; 32]),
            work: Work::Link,
        };
        let mut link = demand(Class::Ordinary, 0, 4096 * MIB);
        link.unit = Some(unit);
        policy.ask(key(u64::from(request)), link, Vec::new()).unwrap();
    }
    for slot in 0..7u16 {
        let grant = take(&mut policy, free);
        assert_eq!(grant, (u64::from(slot) + 1, vec![slot], 5760 * MIB));
        free -= grant.2;
    }
    assert!(policy.next(&room(free), false).is_none());
    assert_eq!(reasons(&policy, &room(free), false), [(key(8), Wait::Memory)]);
    assert_eq!(policy.release(key(1)), [0]);
    assert_eq!(take(&mut policy, free + 5760 * MIB), (8, vec![0], 5760 * MIB));
}

/// Contract: a link with a sample reserves its last peak and a quarter, and at least its input bytes. A sample of the
/// footprint holds no file page of an input. Each link that reads a library shares its pages, and the host drops them
/// first, so a link adds no input bytes to its footprint. Catches a known link that reserves its footprint and its
/// inputs: a link of Bevy with a footprint of 1.1 GiB then reserved 4.1 GiB, and the links of a build ran one at a
/// time. Oracle: with 160 MiB of inputs, a footprint of 64 MiB gives the 160 MiB of the inputs, a footprint of
/// 200 MiB gives 250 MiB, which rounds to 256 MiB, and a kernel charge of 224 MiB gives 280 MiB.
#[test]
fn a_link_with_a_sample_reserves_its_peak_and_not_its_inputs_again() {
    const MIB: u64 = 1024 * 1024;
    let unit = Unit {
        key: B3::from_bytes([1; 32]),
        work: Work::Link,
    };
    let mut policy = Policy::new(2, Vec::new(), 1024 * MIB);
    let mut link = demand(Class::Ordinary, 0, 160 * MIB);
    link.unit = Some(unit);
    for (measure, peak, memory) in [
        (Measure::ResidentSample, 64 * MIB, 160 * MIB),
        (Measure::ResidentSample, 200 * MIB, 256 * MIB),
        (Measure::ChargedKernel, 224 * MIB, 280 * MIB),
    ] {
        policy.observe(Sample { unit, peak, measure });
        policy.ask(key(1), link.clone(), Vec::new()).unwrap();
        assert_eq!(take(&mut policy, 1024 * MIB), (1, vec![0], memory));
        policy.release(key(1));
    }
}

/// Contract: the history holds the newest sample of each unit of work. A full history drops its oldest sample of at
/// most 512 MiB, which the default covers. Catches the loss of the oldest sample, which let the small fixtures of
/// other workspaces push out the peak of the lib of subrosa, so that its next compile took the 640 MiB default.
/// Catches the loss of the lightest sample, which kept each new light unit out of a full history, so that each test
/// case took the 640 MiB default. Catches a unit that keeps an older sample. Oracle: hand-derived byte counts. The
/// 48 MiB sample of `small` replaces its 100 MiB sample. The 8 MiB sample of `light` fills the history, and the oldest
/// 32 MiB fixture goes.
#[test]
fn a_full_history_keeps_the_newest_sample_of_each_unit_and_drops_the_oldest_light_one() {
    const MIB: u64 = 1024 * 1024;
    let unit = |id: u64| {
        let mut bytes = [0; 32];
        bytes[..8].copy_from_slice(&id.to_le_bytes());
        Unit {
            key: B3::from_bytes(bytes),
            work: Work::Compile,
        }
    };
    let observe = |policy: &mut Policy, unit, peak| {
        policy.observe(Sample {
            unit,
            peak,
            measure: Measure::ResidentSample,
        });
    };
    let mut policy = Policy::new(1, Vec::new(), 4096 * MIB);
    let (small, heavy, first, light) = (unit(1), unit(2), 3, unit(HISTORY as u64 + 1));
    observe(&mut policy, small, 100 * MIB);
    observe(&mut policy, heavy, 2048 * MIB);
    for id in first..HISTORY as u64 + 1 {
        observe(&mut policy, unit(id), 32 * MIB);
    }
    observe(&mut policy, small, 48 * MIB);
    observe(&mut policy, light, 8 * MIB);
    assert_eq!(policy.history().len(), HISTORY);
    for (request, (unit, memory)) in [
        (heavy, 2560 * MIB),
        (small, 64 * MIB),
        (unit(first), 640 * MIB),
        (unit(first + 1), 40 * MIB),
        (light, 16 * MIB),
    ]
    .into_iter()
    .enumerate()
    {
        let request = request as u64;
        let ask = Demand {
            unit: Some(unit),
            ..demand(Class::Ordinary, 0, 0)
        };
        policy.ask(key(request), ask, Vec::new()).unwrap();
        assert_eq!(take(&mut policy, 4096 * MIB), (request, vec![0], memory));
        policy.release(key(request));
    }
}

/// Contract: an estimate from history above the action capacity takes that capacity, or the free bytes
/// when they are less, and the request runs alone. It waits while another grant runs. Then it starts, also when free
/// bytes stay below the capacity. An explicit demand above the capacity fails. Catches a refused estimate (SR5023 when
/// a large crate builds again), a wait for the byte credits of live runtimes, which never end, and a limit that also
/// admits a retry demand. Also catches a grant above the free bytes. When the credits of live runtimes exceed the
/// runtime reserve, the ledger refuses such a grant in each round, and no request of any client starts. Oracle: a
/// 1000 MiB peak gives 1256 MiB, above the 1024 MiB capacity, and the grant takes the 1000 MiB that are free. A root of
/// an enforced limit of 1024 MiB has a capacity of 768 MiB, and its grant takes the 500 MiB that are free.
#[test]
fn an_estimate_above_the_capacity_runs_alone_with_the_capacity() {
    const MIB: u64 = 1024 * 1024;
    let heavy = Unit {
        key: B3::from_bytes([1; 32]),
        work: Work::Compile,
    };
    let mut policy = Policy::new(2, Vec::new(), 1024 * MIB);
    policy.observe(Sample {
        unit: heavy,
        peak: 1000 * MIB,
        measure: Measure::ResidentSample,
    });
    let ask = |memory| Demand {
        unit: Some(heavy),
        ..demand(Class::Ordinary, 0, memory)
    };
    policy
        .ask(key(1), demand(Class::Ordinary, 0, 8 * MIB), Vec::new())
        .unwrap();
    assert_eq!(take(&mut policy, 1024 * MIB), (1, vec![0], 8 * MIB));
    policy.ask(key(2), ask(0), Vec::new()).unwrap();
    assert!(policy.next(&room(1016 * MIB), false).is_none());
    assert_eq!(reasons(&policy, &room(1016 * MIB), false), [(key(2), Wait::Memory)]);
    policy.release(key(1));
    assert_eq!(take(&mut policy, 1000 * MIB), (2, vec![0], 1000 * MIB));
    policy.release(key(2));
    policy
        .ask(
            key(3),
            ask(0),
            vec![Limit {
                id: 1,
                bytes: 1024 * MIB,
            }],
        )
        .unwrap();
    assert_eq!(take(&mut policy, 500 * MIB), (3, vec![0], 500 * MIB));
    policy.release(key(3));
    policy.ask(key(8), ask(200 * MIB), Vec::new()).unwrap();
    assert!(policy.next(&room(170 * MIB), false).is_none());
    assert_eq!(
        policy.waits(&room(170 * MIB), false).next(),
        Some((
            key(8),
            Decision {
                reason: Wait::Memory,
                requested: 200 * MIB,
                available: 170 * MIB,
            }
        ))
    );
    assert_eq!(take(&mut policy, 200 * MIB), (8, vec![0], 200 * MIB));
    policy.release(key(8));
    assert_eq!(
        policy.ask(
            key(4),
            ask(769 * MIB),
            vec![Limit {
                id: 1,
                bytes: 1024 * MIB
            }]
        ),
        Err("the memory estimate exceeds the complete action capacity")
    );
}

/// Contract: the retry of an action that the host killed asks the action capacity, and runs alone with
/// the bytes that are free, as an estimate above the capacity does. Catches a retry that waits with no end, because the
/// credits of the runtime that asks keep the free bytes below the capacity. Oracle: a capacity of 1024 MiB with 8 MiB
/// of credits, so 1016 MiB are free, and the retry waits only for the grant that runs.
#[test]
fn a_demand_at_the_capacity_runs_alone_beside_the_credits_of_live_runtimes() {
    const MIB: u64 = 1024 * 1024;
    let mut policy = Policy::new(2, Vec::new(), 1024 * MIB);
    policy
        .ask(key(1), demand(Class::Ordinary, 0, 8 * MIB), Vec::new())
        .unwrap();
    assert_eq!(take(&mut policy, 1016 * MIB), (1, vec![0], 8 * MIB));
    policy
        .ask(key(2), demand(Class::Ordinary, 0, 1024 * MIB), Vec::new())
        .unwrap();
    let waits = reasons(&policy, &room(1008 * MIB), false);
    policy.release(key(1));
    assert_eq!(
        (waits, take(&mut policy, 1016 * MIB)),
        (vec![(key(2), Wait::Memory)], (2, vec![0], 1016 * MIB))
    );
}

/// Contract: when no grant runs, the oldest waiter that needs the whole machine wins before a newer
/// request of higher preference or priority. Such a request fits only at that moment, and it withholds nothing while it
/// waits. The bound of eight grants still comes first. Catches a pick by priority alone: a bench, or a compile that runs
/// alone, then loses each idle moment to the next compile. Also catches a preference that ends the bound, so that a
/// loop of benches stops each compile. Oracle: two slots. An exclusive request and a request at the capacity win in
/// their order before a newer interactive request of priority 100. Then request 10 fits at each idle moment beside a
/// new exclusive request, and wins after eight of them.
#[test]
fn the_oldest_request_for_the_whole_machine_wins_when_no_grant_runs() {
    let mut policy = Policy::new(2, Vec::new(), 1000);
    policy.ask(key(1), demand(Class::Exclusive, 0, 0), Vec::new()).unwrap();
    policy
        .ask(key(2), demand(Class::Ordinary, 0, 1000), Vec::new())
        .unwrap();
    policy
        .ask(key(3), demand(Class::Interactive, 100, 0), Vec::new())
        .unwrap();
    let mut order = Vec::new();
    for _ in 0..3 {
        let (request, ..) = take(&mut policy, 1000);
        order.push(request);
        policy.release(key(request));
    }
    assert_eq!(order, [1, 2, 3]);
    policy.ask(key(10), demand(Class::Ordinary, 0, 0), Vec::new()).unwrap();
    let mut order = Vec::new();
    for request in 11..=19 {
        policy
            .ask(key(request), demand(Class::Exclusive, 0, 0), Vec::new())
            .unwrap();
        let (selected, ..) = take(&mut policy, 1000);
        order.push(selected);
        policy.release(key(selected));
    }
    assert_eq!(order, [11, 12, 13, 14, 15, 16, 17, 18, 10]);
}

/// Contract: a request that waits withholds no capacity. An exclusive request, and a request
/// that needs more memory than is free, stop no request that fits, also after eight other grants. Catches a queue that
/// stops each new grant until the machine drains. A command that holds a slot while it waits for another command, which
/// needs a grant, then never ends, so the machine never drains. Oracle: two slots and 1000 bytes. Request 1 holds slot 0
/// and 600 bytes. Request 2 is exclusive, and request 3 needs 500 bytes. Eight grants pass on slot 1, and request 18
/// then gets slot 1 too. After request 1 returns, the oldest waiter that fits wins: the exclusive request takes both
/// slots and runs alone, and then request 3 starts.
#[test]
fn a_request_that_waits_withholds_no_capacity() {
    let mut policy = Policy::new(2, Vec::new(), 1000);
    policy.ask(key(1), demand(Class::Ordinary, 0, 600), Vec::new()).unwrap();
    assert_eq!(take(&mut policy, 1000), (1, vec![0], 600));
    policy.ask(key(2), demand(Class::Exclusive, 0, 0), Vec::new()).unwrap();
    policy.ask(key(3), demand(Class::Ordinary, 0, 500), Vec::new()).unwrap();
    for request in 10..=18 {
        policy
            .ask(key(request), demand(Class::Ordinary, 0, 0), Vec::new())
            .unwrap();
        assert_eq!(take(&mut policy, 400), (request, vec![1], 0));
        assert_eq!(policy.release(key(request)), [1]);
    }
    assert_eq!(
        reasons(&policy, &room(400), false),
        [(key(2), Wait::Exclusive), (key(3), Wait::Memory)]
    );
    assert_eq!(policy.release(key(1)), [0]);
    assert_eq!(take(&mut policy, 1000), (2, vec![0, 1], 0));
    assert!(policy.next(&room(1000), false).is_none());
    assert_eq!(policy.release(key(2)), [0, 1]);
    assert_eq!(take(&mut policy, 1000), (3, vec![0], 500));
}

/// Contract: an action waits at most for the tests of its command that already run. While a compile holds the memory that
/// the action needs, tests start beside that compile. Once only tests hold it, no other test of the command starts.
/// Catches a queue of tests in which the action waits until the last one ran. Also catches a rule that starts no test
/// while the compile runs. Oracle: two CPU slots and 1000 bytes. Request 1 compiles in 500 bytes, and request 2 needs
/// 700 bytes, or the whole capacity. The test 3 takes 400 bytes beside the compile. After the compile, the test 4 fits
/// and waits, and a test of another command can start. After the test 3, request 2 starts.
#[test]
fn an_action_waits_only_for_the_tests_that_run() {
    let test = |memory| Demand {
        cores: 0,
        ..demand(Class::Ordinary, 1, memory)
    };
    for needed in [700, 1000] {
        let mut policy = Policy::new(2, Vec::new(), 1000);
        policy.ask(key(1), demand(Class::Ordinary, 2, 500), Vec::new()).unwrap();
        assert_eq!(take(&mut policy, 1000), (1, vec![0], 500));
        policy
            .ask(key(2), demand(Class::Ordinary, 2, needed), Vec::new())
            .unwrap();
        policy.ask(key(3), test(400), Vec::new()).unwrap();
        assert_eq!(take(&mut policy, 500), (3, vec![1], 400));
        assert_eq!(policy.release(key(1)), [0]);
        policy.ask(key(4), test(100), Vec::new()).unwrap();
        assert!(policy.next(&room(600), false).is_none());
        assert_eq!(
            reasons(&policy, &room(600), false),
            [(key(2), Wait::Memory), (key(4), Wait::Memory)]
        );
        let other = Key { client: 2, request: 4 };
        policy.ask(other, test(100), Vec::new()).unwrap();
        assert_eq!(policy.next(&room(600), false).unwrap().key, other);
        policy.release(other);
        assert_eq!(policy.release(key(3)), [1]);
        assert_eq!(take(&mut policy, 1000), (2, vec![0], needed));
    }
}

/// Contract: a command that holds no grant takes the next free capacity, and only the tests that run can keep it from its
/// memory. So a small command waits for the next test of a large `sr test` that ends, or for the few tests whose memory
/// it needs. Catches an order by the critical path alone: each compile of the small command then waits for nine tests.
/// Also catches tests that take each freed byte: a compile that needs more than one test gives back then waits for the
/// whole run. Also catches a rule that stops a command that runs no test: a running test that waits for that command
/// then never ends. Oracle: 1000 bytes. Three tests of 300 bytes run, and a fourth one with the longest path waits. A
/// compile of 300 bytes starts after one test, and one of 600 bytes after two. A test of a third command starts at once.
#[test]
fn a_command_that_holds_no_grant_waits_only_for_the_tests_that_run() {
    let test = |memory| Demand {
        cores: 0,
        ..demand(Class::Ordinary, 100, memory)
    };
    for (needed, ends) in [(300, 1), (600, 2)] {
        let mut policy = Policy::new(2, Vec::new(), 1000);
        for request in 1..=4 {
            policy.ask(key(request), test(300), Vec::new()).unwrap();
        }
        for request in 1..=3 {
            assert_eq!(take(&mut policy, 300).0, request);
        }
        let [small, nested] = [2, 3].map(|client| Key { client, request: 1 });
        policy
            .ask(small, demand(Class::Ordinary, 1, needed), Vec::new())
            .unwrap();
        policy.ask(nested, test(100), Vec::new()).unwrap();
        assert_eq!(policy.next(&room(100), false).unwrap().key, nested);
        policy.release(nested);
        for ended in 1..=ends {
            assert!(policy.next(&room(300 * ended - 200), false).is_none());
            policy.release(key(ended));
        }
        assert_eq!(policy.next(&room(300 * ends + 100), false).unwrap().key, small);
    }
}

/// Contract: the starvation bound holds beside a waiter that does not fit. After eight other grants, the
/// oldest waiter that fits wins one grant, also while an older exclusive request waits. Catches a fair grant that goes
/// to the oldest waiter only, and only when that one fits. A bench that waits then ends the bound of each other
/// waiter. Oracle: two slots. Request 1 holds slot 0. Request 2 is exclusive and waits. Request 3 has priority 1.
/// Requests 11 to 19 have priority 100, and one comes for each grant on slot 1. Request 3 takes the ninth grant.
#[test]
fn the_oldest_waiter_that_fits_wins_beside_one_that_does_not() {
    let mut policy = Policy::new(2, Vec::new(), 1000);
    policy.ask(key(1), demand(Class::Ordinary, 0, 0), Vec::new()).unwrap();
    assert_eq!(take(&mut policy, 1000), (1, vec![0], 0));
    policy.ask(key(2), demand(Class::Exclusive, 0, 0), Vec::new()).unwrap();
    policy.ask(key(3), demand(Class::Ordinary, 1, 0), Vec::new()).unwrap();
    let mut order = Vec::new();
    for request in 11..=19 {
        policy
            .ask(key(request), demand(Class::Ordinary, 100, 0), Vec::new())
            .unwrap();
        let (selected, slots, _) = take(&mut policy, 1000);
        assert_eq!(slots, [1]);
        order.push(selected);
        policy.release(key(selected));
    }
    assert_eq!(order, [11, 12, 13, 14, 15, 16, 17, 18, 3]);
}

/// Contract: optional work takes no slot only while a queued request waits for a CPU slot. A request that
/// waits for the whole machine, or for memory, cannot use a free slot, so it withholds none. Catches a queue in which
/// each waiter stops optional work: a bench that waits then keeps each compile of the machine at one thread. Oracle:
/// two slots and 1000 bytes. Request 1 holds slot 0 and 600 bytes, so slot 1 is spare. It stays spare beside the
/// exclusive request 2 and beside request 3, which needs 500 bytes. Request 4 needs two slots and no bytes, so it waits
/// for a slot, and no slot is spare. When it goes, slot 1 is spare again. A running exclusive grant leaves none.
#[test]
fn only_a_wait_for_a_cpu_slot_withholds_optional_work() {
    let mut policy = Policy::new(2, Vec::new(), 1000);
    policy.ask(key(1), demand(Class::Ordinary, 0, 600), Vec::new()).unwrap();
    assert_eq!(take(&mut policy, 1000), (1, vec![0], 600));
    assert_eq!((policy.spare(&room(400)), policy.contended(&room(400))), (1, false));
    policy.ask(key(2), demand(Class::Exclusive, 0, 0), Vec::new()).unwrap();
    policy.ask(key(3), demand(Class::Ordinary, 0, 500), Vec::new()).unwrap();
    assert_eq!(
        reasons(&policy, &room(400), false),
        [(key(2), Wait::Exclusive), (key(3), Wait::Memory)]
    );
    assert_eq!((policy.spare(&room(400)), policy.contended(&room(400))), (1, false));
    let two = Demand {
        cores: 2,
        ..demand(Class::Ordinary, 0, 0)
    };
    policy.ask(key(4), two, Vec::new()).unwrap();
    assert_eq!((policy.spare(&room(400)), policy.contended(&room(400))), (0, true));
    assert_eq!(policy.release(key(4)), []);
    assert_eq!((policy.spare(&room(400)), policy.contended(&room(400))), (1, false));
    assert_eq!(policy.release(key(1)), [0]);
    assert_eq!(take(&mut policy, 1000), (2, vec![0, 1], 0));
    assert_eq!((policy.spare(&room(1000)), policy.contended(&room(1000))), (0, false));
}

/// One running compiler can use the last CPU while a case takes memory from the same controller.
/// Pressure or 63 MiB of controller room must block a 64 MiB case, even with 512 MiB free on the host.
/// A recovered exclusive row must block the same request until native cleanup releases it.
#[test]
fn test_memory_respects_each_limit_while_the_last_cpu_is_busy() {
    const MIB: u64 = 1 << 20;
    let mut policy = Policy::new(1, Vec::new(), 1024 * MIB);
    let parent = Limit {
        id: 3,
        bytes: 768 * MIB,
    };
    let child = Limit {
        id: 4,
        bytes: 512 * MIB,
    };
    let unit = Unit {
        key: B3::from_bytes([9; 32]),
        work: Work::Test,
    };
    policy.observe(Sample {
        unit,
        peak: 48 * MIB,
        measure: Measure::ResidentSample,
    });
    policy.hold(0, Resource::Cpu);
    let test = Demand {
        cores: 0,
        unit: Some(unit),
        ..demand(Class::Ordinary, 1, 0)
    };
    policy.ask(key(1), test.clone(), vec![parent, child]).unwrap();
    for (host, outer, inner) in [(63, 512, 256), (512, 63, 256), (512, 256, 63)] {
        let room = Room {
            host: host * MIB,
            limits: vec![(parent, outer * MIB), (child, inner * MIB)],
        };
        assert!(policy.next(&room, false).is_none());
        assert_eq!(reasons(&policy, &room, false), [(key(1), Wait::Memory)]);
    }
    let room = room(64 * MIB);
    assert!(policy.next(&room, true).is_none());
    assert_eq!(reasons(&policy, &room, true), [(key(1), Wait::Pressure)]);
    let grant = policy.next(&room, false).unwrap();
    assert_eq!(
        (grant.resource, grant.memory, &grant.slots[..]),
        (Resource::TestMemory, 64 * MIB, &[1][..])
    );
    policy.start(&grant);
    assert_eq!(policy.release(key(1)), [1]);
    policy.freed(0);
    policy.hold(0, Resource::Exclusive);
    policy.ask(key(2), test, vec![parent, child]).unwrap();
    assert!(policy.next(&room, false).is_none());
    assert_eq!(reasons(&policy, &room, false), [(key(2), Wait::Exclusive)]);
    policy.freed(0);
    assert_eq!(take(&mut policy, 64 * MIB), (2, vec![0], 64 * MIB));
}

/// Contract: a request that waits for memory starts one case at most, also when a lighter case of its run comes in, or
/// when it ends, at any moment. Catches a second case after a late offer, a case that starts after the end of its
/// request, and a case of another client. Oracle: one busy CPU row leaves row 1. The heavy case has a peak of 128 MiB, and
/// 64 MiB are free. The light one has a peak of 8 MiB, which rounds to 16 MiB.
#[test]
fn a_waiting_place_grants_one_fitting_case_or_ends() {
    const MIB: u64 = 1 << 20;
    let unit = |byte| Unit {
        key: B3::from_bytes([byte; 32]),
        work: Work::Test,
    };
    let (heavy, light) = (unit(1), unit(2));
    let waiting = || {
        let mut policy = Policy::new(1, Vec::new(), 256 * MIB);
        for (unit, peak) in [(heavy, 128 * MIB), (light, 8 * MIB)] {
            policy.observe(Sample {
                unit,
                peak,
                measure: Measure::ResidentSample,
            });
        }
        policy.hold(0, Resource::Cpu);
        let request = Demand {
            cores: 0,
            unit: Some(heavy),
            ..demand(Class::Ordinary, 1, 0)
        };
        policy.ask(key(1), request, Vec::new()).unwrap();
        assert!(policy.next(&room(64 * MIB), false).is_none());
        policy
    };
    let choice = Choice {
        unit: light,
        memory: 0,
        priority: 1,
    };
    let ends = |mut policy: Policy, rows: &[u16]| {
        assert_eq!(policy.release(key(1)), rows);
        assert_eq!(policy.offer(key(1), &[choice]), None);
        assert!(policy.next(&room(256 * MIB), false).is_none());
    };
    ends(waiting(), &[]);
    let mut offered = waiting();
    assert_eq!(offered.offer(Key { client: 2, request: 1 }, &[choice]), None);
    assert_eq!(offered.offer(key(1), &[choice]), Some(vec![choice]));
    ends(offered, &[]);
    let mut started = waiting();
    started.offer(key(1), &[choice]).unwrap();
    let grant = started.next(&room(64 * MIB), false).unwrap();
    assert_eq!(
        (grant.choice, grant.memory, &grant.slots[..]),
        (Some(choice), 16 * MIB, &[1][..])
    );
    started.start(&grant);
    assert_eq!(started.offer(key(1), &[choice]), None);
    assert!(started.next(&room(256 * MIB), false).is_none());
    ends(started, &[1]);
}

/// A waiting compile offers one CPU place. Catches a small compile that inherits the priority or memory of the head.
/// With 64 MiB free, the other command at priority 5 beats priority 3. The 8 MiB peak needs the 32 MiB minimum.
#[test]
fn a_fitting_action_keeps_its_own_priority_and_reservation() {
    const MIB: u64 = 1 << 20;
    let unit = |byte| Unit {
        key: B3::from_bytes([byte; 32]),
        work: Work::Compile,
    };
    let mut policy = Policy::new(1, Vec::new(), 256 * MIB);
    for (byte, peak) in [(1, 160), (2, 80), (3, 8)] {
        policy.observe(Sample {
            unit: unit(byte),
            peak: peak * MIB,
            measure: Measure::ResidentSample,
        });
    }
    let head = Demand {
        unit: Some(unit(1)),
        ..demand(Class::Ordinary, 10, 0)
    };
    policy.ask(key(1), head, Vec::new()).unwrap();
    let larger = Choice {
        unit: unit(2),
        priority: 8,
        memory: 0,
    };
    let small = Choice {
        unit: unit(3),
        priority: 3,
        memory: 32 * MIB,
    };
    assert_eq!(policy.offer(key(1), &[larger, small]), Some(vec![larger, small]));
    let other = Key { client: 2, request: 2 };
    policy.ask(other, demand(Class::Ordinary, 5, 0), Vec::new()).unwrap();
    assert_eq!(take(&mut policy, 64 * MIB), (2, vec![0], 0));
    assert_eq!(policy.release(other), [0]);
    assert!(policy.next(&room(31 * MIB), false).is_none());
    let grant = policy.next(&room(64 * MIB), false).unwrap();
    assert_eq!(
        (grant.choice, grant.memory, &grant.slots[..]),
        (Some(small), 32 * MIB, &[0][..])
    );
    policy.start(&grant);
    assert_eq!(policy.release(key(1)), [0]);
    assert!(policy.next(&room(256 * MIB), false).is_none());
}

/// Contract: the end of a client returns its slot, and the request of another client with the same number stays. Catches a
/// slot that the ended client keeps, and the loss of the other request. That client then waits with no end. Oracle: one
/// slot. The first client ends before its grant, or after it.
#[test]
fn a_disconnect_keeps_the_request_of_another_client() {
    let (first, second) = (key(1), Key { client: 2, request: 1 });
    for granted in [false, true] {
        let mut policy = Policy::new(1, Vec::new(), 1000);
        for request in [first, second] {
            policy.ask(request, demand(Class::Ordinary, 1, 0), Vec::new()).unwrap();
        }
        if granted {
            assert_eq!(take(&mut policy, 1000), (1, vec![0], 0));
            assert!(policy.next(&room(1000), false).is_none());
        }
        assert_eq!(policy.keys(first.client), [first]);
        assert_eq!(policy.release(first), if granted { &[0][..] } else { &[] });
        let grant = policy.next(&room(1000), false).unwrap();
        assert_eq!((grant.key, grant.slots), (second, vec![0]));
    }
}
