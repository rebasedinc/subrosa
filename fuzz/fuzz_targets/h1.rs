//! HTTP/1.1 client fuzz target. The input is what a server sends: its first byte gives the size of each read, and the
//! rest is the bytes. A connection sends a request, and the next one once a response ends and the connection is idle.
//! Reading never panics, and an error ends the connection for good, also at its close. Each response gives its head
//! before any body byte, one end, and, with no transfer coding, a body of at most its `content-length`.

#![no_main]

use subrosa::sys::net::h1::{Connection, Event};

fn run(data: &[u8]) {
    let Some((&size, server)) = data.split_first() else {
        return;
    };
    let get: [(&[u8], &[u8]); 3] = [(b":method", b"GET"), (b":authority", b"example.com"), (b":path", b"/")];
    let mut connection = Connection::new(4096).expect("the host has memory for the queues");
    assert_eq!(connection.request(&get, None), Ok(()));
    let (mut head, mut length, mut body) = (false, None::<u64>, 0u64);
    let mut failed = None;
    let mut check = |event: Event<'_>| match event {
        Event::Head { fields, .. } => {
            assert!(!head, "a second head before the end");
            head = true;
            length = (fields.get(b"transfer-encoding").is_none())
                .then(|| fields.get(b"content-length"))
                .flatten()
                .and_then(|value| std::str::from_utf8(value).ok()?.trim().parse().ok());
            body = 0;
        }
        Event::Data(bytes) => {
            assert!(head, "a body byte before the head");
            body += bytes.len() as u64;
            assert!(
                length.is_none_or(|length| body <= length),
                "the body passes its content-length"
            );
        }
        Event::End => {
            assert!(head, "an end before the head");
            head = false;
        }
    };
    for read in server.chunks(usize::from(size).max(1)) {
        let result = connection.receive(read, &mut check);
        match (result, failed) {
            (Err(error), None) => failed = Some(error),
            (result, Some(error)) => assert_eq!(result, Err(error), "an error does not end the connection"),
            (Ok(()), None) => {}
        }
        if connection.idle() {
            assert_eq!(connection.request(&get, None), Ok(()));
        }
    }
    let closed = connection.closed(&mut check);
    if let Some(error) = failed {
        assert_eq!(closed, Err(error), "an error does not end the connection");
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
