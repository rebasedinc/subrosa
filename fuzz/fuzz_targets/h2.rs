//! HTTP/2 client fuzz target. The input is what a server sends: its first byte gives the size of each read, and the
//! rest is the bytes. A connection with three open streams reads them, and its consumer takes each body byte after
//! each read. The first stream sends a body of 100,000 bytes within the windows that the server gives. Reading never
//! panics, and an error ends the connection for good. For each stream, the head precedes the body. The body never
//! exceeds its `content-length`. One end or reset closes the stream. No event follows it.

#![no_main]

use std::sync::Arc;

use subrosa::{
    model::hash::FastMap,
    sys::net::{
        h2::{Config, Connection, Event},
        hpack::Indexing,
    },
};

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
    let mut connection = Connection::new(config);
    let get: [(&[u8], &[u8], Indexing); 4] = [
        (b":method", b"GET", Indexing::Incremental),
        (b":scheme", b"https", Indexing::Incremental),
        (b":authority", b"example.com", Indexing::Incremental),
        (b":path", b"/", Indexing::Without),
    ];
    connection.request(&get, Some(Arc::from(vec![0; 100_000])));
    for _ in 0..2 {
        connection.request(&get, None);
    }
    let mut seen: FastMap<u32, Seen> = FastMap::default();
    let mut failed = None;
    for read in server.chunks(usize::from(size).max(1)) {
        let mut taken = Vec::new();
        let result = connection.receive(read, &mut |event| {
            let stream = match event {
                Event::Head { stream, .. }
                | Event::Data { stream, .. }
                | Event::End { stream }
                | Event::Reset { stream, .. } => stream,
                Event::GoAway { .. } => return,
            };
            let state = seen.entry(stream).or_default();
            assert!(!state.closed, "an event after stream {stream} closed");
            match event {
                Event::Head { fields, .. } => {
                    assert!(!state.head, "a second head on stream {stream}");
                    state.head = true;
                    state.length = fields
                        .get(b"content-length")
                        .and_then(|value| std::str::from_utf8(value).ok()?.parse().ok());
                }
                Event::Data { bytes, .. } => {
                    assert!(state.head, "a body byte before the head on stream {stream}");
                    state.body += bytes.len() as u64;
                    assert!(
                        state.length.is_none_or(|length| state.body <= length),
                        "the body passes its length"
                    );
                    taken.push((stream, bytes.len() as u64));
                }
                _ => state.closed = true,
            }
        });
        match (result, failed) {
            (Err(error), None) => failed = Some(error),
            (result, Some(error)) => assert_eq!(result, Err(error), "an error does not end the connection"),
            (Ok(()), None) => {}
        }
        for (stream, count) in taken {
            connection.consumed(stream, count);
        }
        let mut out = Vec::new();
        connection.transmit(&mut out);
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
