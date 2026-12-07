use std::{
    io,
    net::SocketAddr,
    time::{Duration, Instant},
};

use super::{DELAY, Race, Step};

fn started(step: Step) -> SocketAddr {
    match step {
        Step::Start(address) => address,
        other => panic!("{other:?}"),
    }
}

/// Contract (RFC 8305, Sections 4 and 5): attempts alternate address families, starting with the first address's
/// family. Preserves resolver order within each family. The next attempt starts 250 ms after the last one, or at once
/// when an attempt fails. With no address left, it waits for the attempts in flight, and then fails with the error of
/// the last one. Catches attempts exhausting one family first, waiting after failure, or starting simultaneously.
/// Catches lost failure causes. Oracle: the order and the delay of RFC 8305.
#[test]
fn the_race_interleaves_families_and_starts_each_attempt_in_time() {
    let address = |text: &str| text.parse::<SocketAddr>().unwrap();
    let mut race = Race::new(vec![
        address("[2001:db8::1]:443"),
        address("[2001:db8::2]:443"),
        address("192.0.2.1:443"),
        address("192.0.2.2:443"),
        address("192.0.2.3:443"),
    ]);
    let now = Instant::now();
    assert_eq!(started(race.step(now)), address("[2001:db8::1]:443"));
    assert!(matches!(race.step(now), Step::Wait(Some(at)) if at == now + DELAY));
    let later = now + DELAY;
    assert_eq!(started(race.step(later)), address("192.0.2.1:443"));
    race.failed(io::ErrorKind::ConnectionRefused.into());
    assert_eq!(started(race.step(later)), address("[2001:db8::2]:443"));
    assert_eq!(started(race.step(later + DELAY)), address("192.0.2.2:443"));
    assert_eq!(started(race.step(later + DELAY * 2)), address("192.0.2.3:443"));
    assert!(matches!(race.step(later + DELAY * 3), Step::Wait(None)));
    for _ in 0..4 {
        race.failed(io::ErrorKind::TimedOut.into());
    }
    match race.step(later + Duration::from_secs(1)) {
        Step::Failed(error) => assert_eq!(error.kind(), io::ErrorKind::TimedOut),
        other => panic!("{other:?}"),
    }

    let mut v4 = Race::new(vec![address("192.0.2.1:80"), address("[2001:db8::1]:80")]);
    assert_eq!(started(v4.step(now)), address("192.0.2.1:80"));
    assert_eq!(started(v4.step(now + DELAY)), address("[2001:db8::1]:80"));
}
