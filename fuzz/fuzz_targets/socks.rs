//! SOCKS5 fuzz target. The first byte selects the target and whether subrosa has credentials. The rest supplies proxy
//! bytes, first one byte at a time, then whole. The handshake never panics, opens at most once, and gives the start
//! of the tunnel bytes inside the bytes that came. Both reads reach the same outcome.

#![no_main]

use subrosa::sys::net::socks::{Socks5, Target};

fn run(data: &[u8]) {
    let Some((&choice, proxy)) = data.split_first() else {
        return;
    };
    let target = match choice % 3 {
        0 => Target::Name("crates.io"),
        1 => Target::V4([127, 0, 0, 1]),
        _ => Target::V6([0; 16]),
    };
    let credentials = (choice & 0x80 != 0).then_some((&b"user"[..], &b"password"[..]));
    let fresh = || Socks5::new(target, 443, credentials).expect("short names and credentials fit");
    let mut whole = fresh();
    let at_once = whole.receive(proxy);
    let mut bytewise = fresh();
    let mut outcome = Ok(None);
    for (index, byte) in proxy.iter().enumerate() {
        match bytewise.receive(std::slice::from_ref(byte)) {
            Ok(None) => {}
            Ok(Some(at)) => {
                assert!(at <= 1, "the tunnel starts past the byte that came");
                outcome = Ok(Some(index + at));
                break;
            }
            Err(error) => {
                outcome = Err(error);
                break;
            }
        }
    }
    if let Ok(Some(at)) = at_once {
        assert!(at <= proxy.len(), "the tunnel starts past the bytes that came");
    }
    assert_eq!(at_once, outcome, "one read and a byte at a time differ");
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
