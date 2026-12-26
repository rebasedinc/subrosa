//! HTTP/2 client fuzz target. The input is what a server sends: its first byte gives the size of each read, and the
//! rest is the bytes. A connection with three open requests reads them, and its consumer takes each body byte after
//! each read. The first request sends a body of 100,000 bytes within the windows that the server gives. Reading never
//! panics, and an error ends the connection for good. For each request, the head precedes the body. The body never
//! exceeds its `content-length`. One end or reset closes the request. No event follows it.

#![no_main]

use std::sync::Arc;

use subrosa::sys::net::h2::{Config, Connection, Event};

#[derive(Default)]
struct Seen {
    length: Option<u64>,
    body: u64,
    head: bool,
    closed: bool,
}

fn run(data: &[u8]) {
    let Some((&size, server)) = data.split_first() else {
        return;
    };
    let config = Config {
        stream_window: 16_384,
        connection_window: 65_535,
        header_list: 1 << 16,
    };
    let mut connection = Connection::new(config).unwrap();
    let get: [(&[u8], &[u8]); 4] = [
        (b":method", b"GET"),
        (b":scheme", b"https"),
        (b":authority", b"example.com"),
        (b":path", b"/"),
    ];
    let upload: Arc<[u8]> = Arc::from(vec![0; 100_000]);
    for (id, body) in [(0, Some(upload.into())), (1, None), (2, None)] {
        connection.request(id, &get, body).unwrap();
    }
    let mut seen: [Seen; 3] = Default::default();
    let mut failed = None;
    for read in server.chunks(usize::from(size).max(1)) {
        let mut taken = Vec::new();
        let result = connection.receive(read, &mut |event| {
            let (Event::Head { id, .. } | Event::Data { id, .. } | Event::End { id } | Event::Reset { id, .. }) = event;
            let state = &mut seen[id as usize];
            assert!(!state.closed, "an event after request {id} closed");
            match event {
                Event::Head { fields, .. } => {
                    assert!(!state.head, "a second head of request {id}");
                    state.head = true;
                    state.length = fields
                        .get(b"content-length")
                        .and_then(|value| std::str::from_utf8(value).ok()?.parse().ok());
                }
                Event::Data { bytes, .. } => {
                    assert!(state.head, "a body byte before the head of request {id}");
                    state.body += bytes.len() as u64;
                    assert!(
                        state.length.is_none_or(|length| state.body <= length),
                        "the body passes its length"
                    );
                    taken.push((id, bytes.len()));
                }
                Event::End { .. } | Event::Reset { .. } => state.closed = true,
            }
        });
        match (result, failed) {
            (Err(error), None) => failed = Some(error),
            (result, Some(error)) => assert_eq!(result, Err(error), "an error does not end the connection"),
            (Ok(()), None) => {}
        }
        for (id, count) in taken {
            connection.consumed(id, count);
        }
        let mut out = Vec::new();
        connection.transmit(&mut out);
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
