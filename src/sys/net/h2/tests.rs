use std::sync::Arc;

use super::{Config, Connection, Error, Event};

/// The connection preface of a client (RFC 9113, Section 3.4).
const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// The request head of `GET https://example.com/a`.
const GET: [(&[u8], &[u8]); 4] = [
    (b":method", b"GET"),
    (b":scheme", b"https"),
    (b":authority", b"example.com"),
    (b":path", b"/a"),
];

const CONFIG: Config = Config {
    stream_window: 32_768,
    connection_window: 65_536,
    header_list: 1 << 16,
};

/// A frame as the server writes it (RFC 9113, Section 4.1).
fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut bytes = u32::try_from(payload.len()).unwrap().to_be_bytes()[1..].to_vec();
    bytes.extend_from_slice(&[kind, flags]);
    bytes.extend_from_slice(&stream.to_be_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

/// A SETTINGS frame with `settings`.
fn settings(settings: &[(u16, u32)]) -> Vec<u8> {
    let payload: Vec<u8> = (settings.iter())
        .flat_map(|&(id, value)| [id.to_be_bytes().as_slice(), &value.to_be_bytes()].concat())
        .collect();
    frame(0x4, 0, 0, &payload)
}

/// A response head with `:status` from the static table (`88` is 200) and a `content-length` literal of `length`.
fn head(status: u8, length: &str) -> Vec<u8> {
    let mut block = vec![status, 0x0f, 0x0d, u8::try_from(length.len()).unwrap()];
    block.extend_from_slice(length.as_bytes());
    block
}

/// Each event of `server`, which comes in reads of `size` bytes, as text, or the error that ended the connection. Each
/// read gives a part of a body, so the parts of one body join.
fn read(connection: &mut Connection, server: &[u8], size: usize) -> Result<Vec<String>, Error> {
    let mut events: Vec<(String, usize)> = Vec::new();
    for bytes in server.chunks(size) {
        connection.receive(bytes, &mut |event| {
            let (text, count) = match event {
                Event::Head { id, status, fields } => {
                    let fields: Vec<String> = (fields.iter())
                        .map(|(name, value)| format!("{}: {}", name.escape_ascii(), value.escape_ascii()))
                        .collect();
                    (format!("head {id} {status} {fields:?}"), 0)
                }
                Event::Data { id, bytes } => (format!("data {id}"), bytes.len()),
                Event::End { id } => (format!("end {id}"), 0),
                Event::Reset { id, code } => (format!("reset {id} {code}"), 0),
            };
            match events.last_mut() {
                Some((last, total)) if count > 0 && *last == text => *total += count,
                _ => events.push((text, count)),
            }
        })?;
    }
    let text = |(text, count)| match count {
        0 => text,
        count => format!("{text} {count}"),
    };
    Ok(events.into_iter().map(text).collect())
}

/// Each event of `server`, which comes in one read.
fn events(connection: &mut Connection, server: &[u8]) -> Result<Vec<String>, Error> {
    read(connection, server, server.len())
}

/// The frames of the next output of `connection`: the type, the flags, the stream, and the payload of each. Checks the
/// count of the body bytes that the output tells.
fn frames(connection: &mut Connection) -> Vec<(u8, u8, u32, Vec<u8>)> {
    let mut out = Vec::new();
    let body = connection.transmit(&mut out);
    let mut frames = Vec::new();
    let mut at = out.strip_prefix(PREFACE).map_or(0, |_| PREFACE.len());
    while at < out.len() {
        let length = usize::from_be_bytes([0, 0, 0, 0, 0, out[at], out[at + 1], out[at + 2]]);
        let stream = u32::from_be_bytes([out[at + 5], out[at + 6], out[at + 7], out[at + 8]]);
        frames.push((out[at + 3], out[at + 4], stream, out[at + 9..at + 9 + length].to_vec()));
        at += 9 + length;
    }
    let data = frames.iter().filter(|(kind, ..)| *kind == 0x0);
    assert_eq!(body, data.map(|(.., payload)| payload.len()).sum::<usize>());
    frames
}

/// The frames of the next output of `connection`, each as `type flags stream payload-in-hex`.
fn sent(connection: &mut Connection) -> Vec<String> {
    (frames(connection).into_iter())
        .map(|(kind, flags, stream, payload)| {
            let payload: String = payload.iter().map(|byte| format!("{byte:02x}")).collect();
            format!("{kind} {flags} {stream} {payload}")
        })
        .collect()
}

/// A connection after both prefaces, whose server sent `peer`, with the GET requests `ids`.
fn settled(peer: &[(u16, u32)], ids: &[u64]) -> Connection {
    let mut connection = Connection::new(CONFIG).unwrap();
    let server = [settings(peer), frame(0x4, 1, 0, &[])].concat();
    assert_eq!(events(&mut connection, &server), Ok(Vec::new()));
    sent(&mut connection);
    for &id in ids {
        connection.request(id, &GET, None).unwrap();
    }
    connection
}

/// Contract (RFC 9113, Sections 3.4, 5.2, 6.5, 6.7 and 6.9): the preface of subrosa has its settings and its connection
/// window. A response gives its head, its body and its end in order, also when each read has one byte. A window opens
/// again only as the consumer takes the bytes. The connection takes no request past the limit of the server. `:path`
/// goes as never indexed, because a path can hold a secret (RFC 7541, Section 7.1.3). Catches a lost setting, a window
/// that opens early or never, an event for another request, and a path in the compression table. Oracle: each frame by
/// hand from RFC 9113 and RFC 7541. The Huffman code of `example.com` is `2f91d35d055c87a7`.
#[test]
fn a_response_streams_in_order_and_its_windows_open_as_it_is_taken() {
    let mut server = settings(&[(0x3, 1)]);
    server.extend(frame(0x4, 1, 0, &[]));
    server.extend(frame(0x6, 0, 0, b"pingpong"));
    server.extend(frame(0x1, 0x4, 1, &head(0x88, "40000")));
    server.extend(frame(0x0, 0, 1, &[b'x'; 16_384]));
    for size in [server.len(), 1] {
        let mut connection = Connection::new(CONFIG).unwrap();
        let mut preface = Vec::new();
        connection.transmit(&mut preface);
        let ours = settings(&[
            (0x3, 1_024),
            (0x4, 32_768),
            (0x5, 65_536),
            (0x6, 65_536),
            (0x2, 0),
            (0x9, 1),
        ]);
        assert_eq!(preface, [PREFACE, &ours, &frame(0x8, 0, 0, &[0, 0, 0, 1])].concat());
        connection.request(10, &GET, None).unwrap();
        assert_eq!(sent(&mut connection), ["1 5 1 828741882f91d35d055c87a714022f61"]);
        assert_eq!(
            read(&mut connection, &server, size).unwrap(),
            ["head 10 200 [\"content-length: 40000\"]", "data 10 16384"]
        );
        assert_eq!(sent(&mut connection), ["4 1 0 ", "6 1 0 70696e67706f6e67"]);
        assert_eq!(connection.capacity(), 0);
        assert!(connection.request(20, &GET, None).is_err());
        // The window opens once the free bytes reach the bytes that the server can still send.
        connection.consumed(10, 16_383);
        assert_eq!(sent(&mut connection), Vec::<String>::new());
        connection.consumed(10, 1);
        assert_eq!(sent(&mut connection), ["8 0 1 00004000"]);
        assert_eq!(
            events(&mut connection, &frame(0x0, 0, 1, &[b'x'; 16_384])).unwrap(),
            ["data 10 16384"]
        );
        connection.consumed(10, 16_384);
        assert_eq!(sent(&mut connection), ["8 0 1 00004000", "8 0 0 00008000"]);
        assert_eq!(
            events(&mut connection, &frame(0x0, 0x1, 1, &[b'x'; 7_232])).unwrap(),
            ["data 10 7232", "end 10"]
        );
        assert_eq!(connection.capacity(), 1);
        connection.request(20, &GET, None).unwrap();
        assert_eq!(sent(&mut connection), ["1 5 3 8287be14022f61"]);
    }
}

/// Contract (RFC 9113, Sections 5.4 and 8.1): a response that breaks a rule resets only its stream with
/// `PROTOCOL_ERROR` and tells its consumer. A broken rule of the connection ends the connection, and each later read
/// gives the same error. An informational head and trailers give no event. Catches a body that differs from its
/// `content-length`, a 1xx head as the response, and a connection that goes on after its error. Oracle: the rules of
/// RFC 9113, by hand for each server.
#[test]
fn each_broken_response_ends_its_request_and_a_broken_connection_ends() {
    let ok = "head 10 200 [\"content-length: 2\"]";
    let cases: [(&str, Vec<u8>, &[&str]); 7] = [
        (
            "an informational head, then trailers",
            [
                frame(0x1, 0x4, 1, &[0x48, 0x03, b'1', b'0', b'3']),
                frame(0x1, 0x4, 1, &head(0x88, "2")),
                frame(0x0, 0, 1, b"ok"),
                frame(0x1, 0x5, 1, &[0x00, 0x01, b'x', 0x01, b'y']),
            ]
            .concat(),
            &[ok, "data 10 2", "end 10"],
        ),
        (
            "a 304 with the length of its 200",
            frame(0x1, 0x5, 1, &head(0x8b, "2")),
            &["head 10 304 [\"content-length: 2\"]", "end 10"],
        ),
        ("two statuses", frame(0x1, 0x4, 1, &[0x88, 0x89]), &["reset 10 1"]),
        (
            "a body above its length",
            [
                frame(0x1, 0x4, 1, &head(0x88, "2")),
                frame(0x0, 0, 1, b"ok"),
                frame(0x0, 0, 1, b"!"),
            ]
            .concat(),
            &[ok, "data 10 2", "reset 10 1"],
        ),
        (
            "a body below its length",
            [frame(0x1, 0x4, 1, &head(0x88, "2")), frame(0x0, 0x1, 1, b"o")].concat(),
            &[ok, "data 10 1", "reset 10 1"],
        ),
        (
            "trailers with a status",
            [
                frame(0x1, 0x4, 1, &head(0x88, "2")),
                frame(0x0, 0, 1, b"ok"),
                frame(0x1, 0x5, 1, &[0x88]),
            ]
            .concat(),
            &[ok, "data 10 2", "reset 10 1"],
        ),
        (
            "a reset of the server",
            frame(0x3, 0, 1, &7u32.to_be_bytes()),
            &["reset 10 7"],
        ),
    ];
    for (name, server, expected) in cases {
        let mut connection = settled(&[(0x3, 100)], &[10, 20]);
        assert_eq!(events(&mut connection, &server).unwrap(), expected, "{name}");
        // The other request goes on.
        let other = frame(0x1, 0x5, 3, &[0x89]);
        assert_eq!(
            events(&mut connection, &other).unwrap(),
            ["head 20 204 []", "end 20"],
            "{name}"
        );
        assert_eq!(connection.capacity(), 100, "{name}");
    }

    let mut connection = settled(&[], &[10]);
    let error = events(&mut connection, &frame(0x0, 0, 3, b"idle")).unwrap_err();
    for _ in 0..20 {
        assert_eq!(
            events(&mut connection, &frame(0x1, 0x5, 1, &[0x88])).unwrap_err(),
            error
        );
    }
    let goaway = sent(&mut connection).pop().unwrap();
    assert_eq!(goaway, "7 0 0 0000000000000001");
}

/// Contract (RFC 9113, Sections 5.2, 6.4 and 6.8): a GOAWAY refuses each request above its last stream, so that a retry
/// is safe, and the connection takes no more requests. An earlier request completes. A cancelled request, and a request
/// whose body breaks its length, give their bytes back to the window of the connection. Catches a request that waits
/// for ever after a GOAWAY, and a connection window that shrinks with each cancelled download. Oracle: the frames and
/// the windows by hand from RFC 9113.
#[test]
fn goaway_refuses_and_a_cancel_gives_its_window_back() {
    let mut connection = settled(&[], &[10, 20, 30]);
    let goaway = frame(0x7, 0, 0, &[0, 0, 0, 1, 0, 0, 0, 0]);
    assert_eq!(events(&mut connection, &goaway).unwrap(), ["reset 20 7", "reset 30 7"]);
    assert_eq!(
        (connection.capacity(), connection.requests().collect::<Vec<_>>()),
        (0, vec![10])
    );
    assert!(connection.request(40, &GET, None).is_err());
    assert_eq!(
        events(&mut connection, &frame(0x1, 0x5, 1, &[0x89])).unwrap(),
        ["head 10 204 []", "end 10"]
    );

    let mut connection = settled(&[], &[10, 20]);
    sent(&mut connection);
    let mut server = frame(0x1, 0x4, 1, &head(0x88, "40000"));
    server.extend(frame(0x0, 0, 1, &[0; 16_384]));
    assert_eq!(
        events(&mut connection, &server).unwrap(),
        ["head 10 200 [\"content-length: 40000\"]", "data 10 16384"]
    );
    connection.cancel(10);
    assert_eq!(sent(&mut connection), ["3 0 1 00000008"]);
    connection.consumed(10, 16_384);
    // The cancelled 16,384 bytes and the refused 16,384 are half of the connection window.
    let mut server = frame(0x1, 0x4, 3, &head(0x88, "0"));
    server.extend(frame(0x0, 0, 3, &[0; 16_384]));
    assert_eq!(
        events(&mut connection, &server).unwrap(),
        ["head 20 200 [\"content-length: 0\"]", "reset 20 1"]
    );
    assert_eq!(sent(&mut connection), ["3 0 3 00000001", "8 0 0 00008000"]);
}

/// Contract (RFC 9113): the recorded session of a real server gives three whole bodies on one connection, in reads of
/// each size. Catches a frame cut at the end of a read, a body of another request, and a field that does not decode.
/// Oracle: the SHA-256 of each body as curl fetched it (`tests/fixtures/h2/SOURCE.md`).
#[test]
fn a_session_of_a_real_server_replays_to_its_bodies() {
    let recorded = include_bytes!("../../../../tests/fixtures/h2/nghttp2-org.bin");
    // Each read of the session: its length in 4 bytes, then its bytes.
    let mut reads = Vec::new();
    let mut rest = &recorded[..];
    while let Some((length, tail)) = rest.split_first_chunk::<4>() {
        let (read, tail) = tail.split_at(u32::from_be_bytes(*length) as usize);
        reads.push(read);
        rest = tail;
    }
    assert_eq!(reads.len(), 35);
    for size in [1, 7, 1_000, 1 << 16] {
        // The recording does not follow the windows of this run, so they hold each body whole.
        let mut connection = Connection::new(Config {
            stream_window: 65_535,
            connection_window: 1 << 20,
            ..CONFIG
        })
        .unwrap();
        for id in 0..3 {
            connection.request(id, &GET, None).unwrap();
        }
        let (mut bodies, mut ends) = (vec![Vec::new(); 3], Vec::new());
        for chunk in reads.iter().flat_map(|read| read.chunks(size)) {
            connection
                .receive(chunk, &mut |event| match event {
                    Event::Head { id, status, fields } => {
                        assert_eq!((status, fields.get(b"server")), (200, Some(&b"nghttpx"[..])), "{id}");
                    }
                    Event::Data { id, bytes } => bodies[usize::try_from(id).unwrap()].extend(bytes),
                    Event::End { id } => ends.push(id),
                    Event::Reset { id, code } => panic!("request {id} ended with {code}"),
                })
                .unwrap();
        }
        let digests: Vec<String> = bodies
            .iter()
            .map(|body| crate::digest::Sha256::of(body).hex().digits(64).to_owned())
            .collect();
        assert_eq!(
            digests,
            [
                "347857cd908d19b1bcd03b67253b738f0ce9f3423af39e380527e6428aaf5ba7",
                "80d4404b834c034238ac2e3caeb3a6f24dd093432fd13c5f0e64da9b0d9334bb",
                "1fdaffe914ed426ded759ebe01a14d99bf13fc475376d28dda73bc7b82244010",
            ],
            "reads of {size}"
        );
        ends.sort_unstable();
        assert_eq!(ends, [0, 1, 2]);
    }
}

/// Contract (RFC 9113, Sections 6.1, 6.9 and 8.1): the body of a request goes out whole within the windows of the
/// server, with at most 16 KiB more in each transmit. The transmit tells the exact count of its body bytes, which the
/// stall check of the client reads. A response that ends before the body of its request resets the stream with CANCEL,
/// and no more of the body goes. Catches a body cut or sent twice, a slow upload that looks stalled, and a body that
/// goes on after its response. Oracle: the windows by hand. The stream takes 65,536 bytes, and the connection takes
/// 65,535 until its update. The next update of the stream gives 9 bytes, and the last one the rest.
#[test]
fn a_request_body_goes_out_within_each_window() {
    let mut connection = settled(&[(0x4, 65_536)], &[]);
    let mut put = GET;
    put[0] = (b":method", b"PUT");
    let body: Vec<u8> = (0..=255).cycle().take(100_000).collect();
    let payload = || Some(Arc::<[u8]>::from(body.as_slice()).into());
    connection.request(10, &put, payload()).unwrap();
    let head = frames(&mut connection);
    assert_eq!((head[0].0, head[0].1, head[0].2), (0x1, 0x4, 1));
    let mut received = head[1].3.clone();
    assert_eq!(received.len(), 16_384);
    // The DATA frames of each transmit until the windows hold the body, as `flags length`.
    let mut drain = |connection: &mut Connection| {
        let mut lengths = Vec::new();
        loop {
            let frames = frames(connection);
            if frames.is_empty() {
                return lengths;
            }
            for (kind, flags, stream, payload) in frames {
                assert_eq!((kind, stream), (0x0, 1));
                lengths.push(format!("{flags} {}", payload.len()));
                received.extend(payload);
            }
        }
    };
    assert_eq!(drain(&mut connection), ["0 16384", "0 16384", "0 16383"]);
    for (stream, credit, expected) in [
        (0, 200_000u32, &["0 1"][..]),
        (1, 9, &["0 9"]),
        (1, 200_000, &["0 16375", "0 16384", "1 1696"]),
    ] {
        let update = frame(0x8, 0, stream, &credit.to_be_bytes());
        assert_eq!(events(&mut connection, &update), Ok(Vec::new()));
        assert_eq!(drain(&mut connection), expected);
    }
    assert!(received == body);

    // The server answers whole after the first part of the body.
    connection.request(20, &put, payload()).unwrap();
    assert_eq!(frames(&mut connection).len(), 2);
    assert_eq!(
        events(&mut connection, &frame(0x1, 0x5, 3, &[0x89])).unwrap(),
        ["head 20 204 []", "end 20"]
    );
    assert_eq!(sent(&mut connection), ["3 0 3 00000008"]);
}
