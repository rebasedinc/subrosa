use super::{Run, Step, Timings, Waits, runs};
use crate::format::events::{Action, End, Event, Kind, Log, Wait};

/// A build by hand with two tokens: `util` ← `mid` ← `app`, and `tool` beside them, which `app` also needs. `util` and
/// `tool` run at once, `mid` runs on the token of `util`, and `app` takes an earlier result.
fn log() -> Log {
    let event = |at, action, kind| Event { at, action, kind };
    let action = |name, needs: &[u32]| Action {
        name,
        needs: needs.to_vec(),
    };
    let (lane, token) = (Kind::Wait(Wait::Lane), Kind::Wait(Wait::Token));
    Log {
        operation: "1-2-3".to_owned(),
        generation: 1,
        tokens: 2,
        names: ["util", "mid", "app", "tool"].map(str::to_owned).to_vec(),
        actions: vec![action(0, &[]), action(1, &[0]), action(2, &[3, 1]), action(3, &[])],
        tests: 0,
        events: vec![
            event(0, 0, lane),
            event(0, 3, lane),
            event(2, 0, token),
            event(3, 0, Kind::Start),
            event(3, 3, token),
            event(4, 3, Kind::Start),
            event(40, 0, Kind::Metadata),
            event(100, 0, Kind::End(End::Ran, 90)),
            event(101, 1, lane),
            event(102, 1, Kind::Wait(Wait::Claim)),
            event(103, 1, Kind::Wait(Wait::Memory)),
            event(104, 1, Kind::Wait(Wait::Pressure)),
            event(104, 1, Kind::Wait(Wait::Exclusive)),
            event(104, 1, token),
            event(105, 1, Kind::Start),
            event(150, 3, Kind::End(End::Ran, 140)),
            event(155, 1, Kind::Metadata),
            event(300, 1, Kind::End(End::Ran, 190)),
            event(301, 2, lane),
            event(302, 2, Kind::End(End::Reused, 0)),
        ],
        reasons: Vec::new(),
    }
}

/// Contract (module doc): the critical path is the chain of the action that ended last,
/// through the need that ended last. A wait lasts until the next event of its action. A start takes the lowest free
/// token, which it holds until its end. The slowest actions are those whose processes ran longest, each with the time
/// after its metadata, which a binary has none of. Catches a path through another need and a wait measured to another
/// event or attributed to another reason. Catches a token other than the lowest free token. Catches a hit counted as
/// a run and code generation measured from another event. Oracle: each value by hand from [`log`].
#[test]
fn timings_come_from_the_events_of_the_log() {
    let timings = Timings::of(log());
    let step = |action, wait, run| Step { action, wait, run };
    assert_eq!(timings.wall, 302);
    assert_eq!(timings.ends, [3, 1, 0, 0]);
    assert_eq!(timings.critical, [step(0, 3, 97), step(1, 4, 195), step(2, 1, 0)]);
    assert_eq!(
        timings.slowest,
        [(1, 190, Some(140)), (3, 140, None), (0, 90, Some(53))]
    );
    let waits = |count, total, longest| Waits {
        count,
        total,
        longest: Some(longest),
    };
    assert_eq!(
        timings.waits,
        [
            waits(4, 7, (3, 3)),
            waits(3, 3, (0, 1)),
            Waits::default(),
            waits(1, 1, (1, 1)),
            Waits::default(),
            waits(1, 1, (1, 1)),
            waits(1, 0, (1, 0)),
            waits(1, 0, (1, 0))
        ]
    );
    assert_eq!(timings.tokens, [292, 146]);
    let run = |action, token, start, end| Run {
        action,
        token,
        start,
        end,
        how: End::Ran,
    };
    assert_eq!(
        runs(&timings.log),
        [run(0, 0, 3, 100), run(3, 1, 4, 150), run(1, 0, 105, 300)]
    );
}

/// Contract (module doc): the critical path holds each action once, even when log needs form a cycle. An action that
/// never waits has no wait. Catches a walk that never ends, and a skipped action that waits from the start of the
/// build. Oracle: in the first case `util` and `mid` need each other. In the second, `mid` fails, so `app` is skipped
/// at the end of `mid`, with no wait, and is the action that ended last.
#[test]
fn the_critical_path_of_odd_logs() {
    let mut round = log();
    round.actions[0].needs = vec![1];
    let chain: Vec<u32> = Timings::of(round).critical.iter().map(|step| step.action).collect();
    assert_eq!(chain, [0, 1, 2]);
    let mut failed = log();
    failed.events.retain(|event| event.at <= 105);
    failed.events.push(Event {
        at: 300,
        action: 1,
        kind: Kind::End(End::Failed, 190),
    });
    failed.events.push(Event {
        at: 300,
        action: 2,
        kind: Kind::End(End::Skipped, 0),
    });
    let step = |action, wait, run| Step { action, wait, run };
    assert_eq!(
        Timings::of(failed).critical,
        [step(0, 3, 97), step(1, 4, 195), step(2, 0, 0)]
    );
}

/// Contract: an action returns its token when it waits for a producer after starting. Its
/// run ends at that wait. The next start takes that token. The wait lasts until the end of the action, and it counts
/// as a wait for a producer. On the critical path, the run of the action ends at that wait too, because its producer
/// comes before it. Catches tokens retained during waits, producer waits assigned other reasons, and critical steps
/// counting waits as execution. Oracle: by hand. `lib` runs on token 0 from 0 to 90. `a` is ready at 5, starts on
/// token 1 at 10, waits for `lib` from 20, and ends last, at 100. `b` starts at 30 on the token that `a` gave back,
/// and ends at 80. A memory retry returns its token before its next start.
/// `retry` waits for memory at 84, waits for a token at 85, then runs on token 1 from 86 to 95.
#[test]
fn a_wait_for_a_producer_gives_the_token_back() {
    let event = |at, action, kind| Event { at, action, kind };
    let action = |name, needs: &[u32]| Action {
        name,
        needs: needs.to_vec(),
    };
    let log = Log {
        tokens: 2,
        names: ["lib", "a", "b", "retry"].map(str::to_owned).to_vec(),
        actions: vec![action(0, &[]), action(1, &[0]), action(2, &[0]), action(3, &[])],
        events: vec![
            event(0, 0, Kind::Start),
            event(5, 1, Kind::Wait(Wait::Lane)),
            event(10, 1, Kind::Start),
            event(20, 1, Kind::Wait(Wait::Producer)),
            event(30, 2, Kind::Start),
            event(80, 2, Kind::End(End::Ran, 50)),
            event(82, 3, Kind::Wait(Wait::Lane)),
            event(83, 3, Kind::Start),
            event(84, 3, Kind::Wait(Wait::Memory)),
            event(85, 3, Kind::Wait(Wait::Token)),
            event(86, 3, Kind::Start),
            event(90, 0, Kind::End(End::Ran, 90)),
            event(95, 3, Kind::End(End::Ran, 9)),
            event(100, 1, Kind::End(End::Ran, 10)),
        ],
        ..Log::default()
    };
    let timings = Timings::of(log);
    let run = |action, token, start, end| Run {
        action,
        token,
        start,
        end,
        how: End::Ran,
    };
    assert_eq!(
        runs(&timings.log),
        [
            run(2, 1, 30, 80),
            run(0, 0, 0, 90),
            run(3, 1, 86, 95),
            run(1, 1, 10, 20)
        ]
    );
    let waits = |count, total, longest| Waits {
        count,
        total,
        longest: Some(longest),
    };
    assert_eq!(
        timings.waits,
        [
            waits(2, 6, (1, 5)),
            waits(1, 1, (3, 1)),
            waits(1, 80, (1, 80)),
            Waits::default(),
            Waits::default(),
            waits(1, 1, (3, 1)),
            Waits::default(),
            Waits::default()
        ]
    );
    assert_eq!(timings.tokens, [90, 69]);
    let step = |action, wait, run| Step { action, wait, run };
    assert_eq!(timings.critical, [step(0, 0, 90), step(1, 5, 10)]);
}

/// The timings report keeps ten runs. A slower run displaces the last equal-duration action by its ID.
#[test]
fn the_ten_slowest_actions_break_ties_by_action_id() {
    let mut log = Log {
        names: vec!["unit".to_owned()],
        actions: vec![
            Action {
                name: 0,
                needs: Vec::new()
            };
            12
        ],
        ..Log::default()
    };
    for action in (0..12).rev() {
        let duration = if action == 0 { 2 } else { 1 };
        log.events.push(Event {
            at: 12 - u64::from(action),
            action,
            kind: Kind::End(End::Ran, duration),
        });
    }
    let expected: Vec<_> = [(0, 2, None)]
        .into_iter()
        .chain((1..10).map(|action| (action, 1, None)))
        .collect();
    assert_eq!(Timings::of(log).slowest, expected);
}
