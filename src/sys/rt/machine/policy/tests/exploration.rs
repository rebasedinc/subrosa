use super::*;
use loom::{
    sync::{Arc, Mutex},
    thread,
};

/// A late offer or cancellation must never launch a second case for one place.
/// The driver processes one event at a time. Loom varies the order of offer, dispatch, and cancellation.
#[test]
fn a_waiting_place_grants_one_fitting_case_or_cancels() {
    const MIB: u64 = 1 << 20;
    for cancel in [false, true] {
        loom::model(move || {
            let unit = |byte| Unit {
                key: B3::from_bytes([byte; 32]),
                work: Work::Test,
            };
            let (heavy, light) = (unit(1), unit(2));
            let mut policy = Policy::new(1, Vec::new(), 256 * MIB);
            for (unit, peak) in [(heavy, 128), (light, 8)] {
                policy.observe(Sample {
                    unit,
                    peak: peak * MIB,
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

            // One occupied CPU row leaves row 1 for the selected case. Its 8 MiB peak rounds to 16 MiB.
            let shared = Arc::new(Mutex::new((policy, false, false)));
            let dispatch = move |state: &mut (Policy, bool, bool)| {
                let (policy, granted, cancelled) = state;
                if let Some(grant) = policy.next(&room(64 * MIB), false) {
                    assert!(!*granted && !*cancelled);
                    assert_eq!(
                        (grant.key, grant.case, grant.memory),
                        (key(1), Some(light.key), 16 * MIB)
                    );
                    assert_eq!(grant.slots, [1]);
                    policy.start(&grant);
                    *granted = true;
                }
            };
            let worker = Arc::clone(&shared);
            let offer = thread::spawn(move || {
                let _ = worker.lock().unwrap().0.offer(key(1), &[light.key]);
                dispatch(&mut worker.lock().unwrap());
            });
            {
                let mut state = shared.lock().unwrap();
                dispatch(&mut state);
                if cancel {
                    let rows = state.0.release(key(1));
                    assert_eq!(rows.as_slice(), if state.1 { &[1][..] } else { &[] });
                    state.2 = true;
                }
            }
            offer.join().unwrap();
            let mut state = shared.lock().unwrap();
            dispatch(&mut state);
            if !cancel {
                assert!(state.1);
                assert_eq!(state.0.release(key(1)), [1]);
            }
            assert!(
                state
                    .0
                    .offer(key(1), &[light.key; crate::format::admission::CASES])
                    .is_none()
            );
            assert!(state.0.keys(1).is_empty());
            assert!(state.0.next(&room(256 * MIB), false).is_none());
        });
    }
}
