use std::sync::Arc;

use super::{Config, Connection, Error, Event, code};
use crate::sys::net::hpack::{Decoder, INITIAL, Indexing};

/// A frame as the server writes it (RFC 9113, Section 4.1).
fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut bytes = u32::try_from(payload.len()).unwrap().to_be_bytes()[1..].to_vec();
    bytes.extend_from_slice(&[kind, flags]);
    bytes.extend_from_slice(&stream.to_be_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

/// A SETTINGS frame of the server with `settings`.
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

/// The request head of `GET https://example.com/a`.
const GET: [(&[u8], &[u8], Indexing); 4] = [
    (b":method", b"GET", Indexing::Incremental),
    (b":scheme", b"https", Indexing::Incremental),
    (b":authority", b"example.com", Indexing::Incremental),
    (b":path", b"/a", Indexing::Without),
];

const CONFIG: Config = Config {
    stream_window: 32_768,
    connection_window: 65_536,
    header_list: 1 << 16,
};

/// Each event of `bytes`, as text, or the error that ended the connection.
fn events(connection: &mut Connection, bytes: &[u8]) -> Result<Vec<String>, Error> {
    let mut events = Vec::new();
    connection.receive(bytes, &mut |event| events.push(text(&event)))?;
    Ok(events)
}

fn text(event: &Event<'_>) -> String {
    match event {
        Event::Head { stream, status, fields } => {
            let fields: Vec<String> = (fields.iter())
                .map(|(name, value)| format!("{}: {}", String::from_utf8_lossy(name), String::from_utf8_lossy(value)))
                .collect();
            format!("head {stream} {status} {fields:?}")
        }
        Event::Data { stream, bytes } => format!("data {stream} {}", bytes.len()),
        Event::End { stream } => format!("end {stream}"),
        Event::Reset { stream, code } => format!("reset {stream} {code}"),
        Event::GoAway { last, code } => format!("goaway {last} {code}"),
    }
}

/// The frames of the output of `connection`: the type, the flags, the stream, and the payload of each.
fn frames(connection: &mut Connection) -> Vec<(u8, u8, u32, Vec<u8>)> {
    let mut out = Vec::new();
    connection.transmit(&mut out);
    let mut frames = Vec::new();
    let mut at = out.strip_prefix(super::PREFACE).map_or(0, |_| super::PREFACE.len());
    while at < out.len() {
        let length = usize::from_be_bytes([0, 0, 0, 0, 0, out[at], out[at + 1], out[at + 2]]);
        let stream = u32::from_be_bytes([out[at + 5], out[at + 6], out[at + 7], out[at + 8]]);
        frames.push((out[at + 3], out[at + 4], stream, out[at + 9..at + 9 + length].to_vec()));
        at += 9 + length;
    }
    frames
}

/// The frames of the output of `connection`, each as `type flags stream payload-in-hex`.
fn sent(connection: &mut Connection) -> Vec<String> {
    (frames(connection).into_iter())
        .map(|(kind, flags, stream, payload)| {
            let payload: String = payload.iter().map(|byte| format!("{byte:02x}")).collect();
            format!("{kind} {flags} {stream} {payload}")
        })
        .collect()
}

/// A connection after its preface, the server SETTINGS with `peer`, and the acknowledgment of subrosa.
fn settled(config: Config, peer: &[(u16, u32)]) -> Connection {
    let mut connection = Connection::new(config);
    sent(&mut connection);
    assert_eq!(events(&mut connection, &settings(peer)), Ok(Vec::new()));
    assert_eq!(sent(&mut connection), ["4 1 0 "]);
    connection
}

/// Contract: RFC 9113, Sections 3.4, 5.2, 6.5, 6.7, 6.9, and 8.1, and RFC 9218.
/// The client sends the magic, then SETTINGS, then WINDOW_UPDATE for the connection.
/// SETTINGS disables push and sets the stream window, frame bound, header-list bound, and priority scheme.
/// A GET sends one HEADERS frame with END_STREAM and END_HEADERS. Its block decodes to the request head.
/// A response gives its head, body, and end in order, with whole or bytewise reads.
/// A window opens again once the consumer takes half of it. subrosa answers PING and acknowledges SETTINGS, also one that
/// sets `SETTINGS_ENABLE_PUSH` to 0. It opens no stream past the server limit. A block larger than the frame size of
/// the server goes on in CONTINUATION frames. Catches wrong settings, broken read boundaries, and events out of order.
/// Also catches a window that opens early or never, a lost PING answer, and a stream past the limit. Catches a push
/// setting of 0 taken as an error, and frames of 16 KiB after the server takes 32 KiB. Oracle: each frame derived by
/// hand from RFC 9113.
#[test]
fn a_response_streams_in_order_and_its_windows_open_as_it_is_taken() {
    let mut connection = Connection::new(CONFIG);
    let mut preface = Vec::new();
    connection.transmit(&mut preface);
    let mut expected = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
    expected.extend(frame(
        0x4,
        0,
        0,
        &[
            0, 2, 0, 0, 0, 0, 0, 4, 0, 0, 0x80, 0, 0, 5, 0, 1, 0, 0, 0, 6, 0, 1, 0, 0, 0, 9, 0, 0, 0, 1,
        ],
    ));
    expected.extend(frame(0x8, 0, 0, &[0, 0, 0, 1]));
    assert_eq!(preface, expected);
    assert_eq!(connection.request(&GET, None), Some(1));
    let mut out = Vec::new();
    connection.transmit(&mut out);
    assert_eq!(out[3..9], [0x1, 0x5, 0, 0, 0, 1]);
    let mut fields = Vec::new();
    let decoded = Decoder::new(INITIAL, 1 << 16).decode(&out[9..], &mut |name, value| {
        fields.push(format!(
            "{}: {}",
            String::from_utf8_lossy(name),
            String::from_utf8_lossy(value)
        ));
    });
    assert_eq!(decoded, Ok(()));
    assert_eq!(
        fields,
        [":method: GET", ":scheme: https", ":authority: example.com", ":path: /a"]
    );

    let mut server = settings(&[(0x2, 0), (0x3, 1), (0x5, 32_768)]);
    server.extend(frame(0x6, 0, 0, b"pingpong"));
    server.extend(frame(0x1, 0x4, 1, &head(0x88, "40000")));
    server.extend(frame(0x0, 0, 1, &[b'x'; 16_384]));
    let whole = events(&mut connection, &server);
    let mut bytewise = Connection::new(CONFIG);
    assert_eq!(bytewise.request(&GET, None), Some(1));
    let mut one = Vec::new();
    for byte in &server {
        one.extend(events(&mut bytewise, std::slice::from_ref(byte)).unwrap());
    }
    assert_eq!(whole, Ok(one));
    assert_eq!(
        whole.unwrap(),
        ["head 1 200 [\"content-length: 40000\"]", "data 1 16384"]
    );
    assert_eq!(sent(&mut connection), ["4 1 0 ", "6 1 0 70696e67706f6e67"]);
    // The server allows one stream, and it is open.
    assert_eq!((connection.capacity(), connection.request(&GET, None)), (0, None));
    // Half of the stream window opens again, then half of the connection window too.
    connection.consumed(1, 16_383);
    assert_eq!(sent(&mut connection), Vec::<String>::new());
    connection.consumed(1, 1);
    assert_eq!(sent(&mut connection), ["8 0 1 00004000"]);
    assert_eq!(
        events(&mut connection, &frame(0x0, 0, 1, &[b'x'; 16_384])),
        Ok(vec!["data 1 16384".to_owned()])
    );
    connection.consumed(1, 16_384);
    assert_eq!(sent(&mut connection), ["8 0 1 00004000", "8 0 0 00008000"]);
    let last = frame(0x0, 0x1, 1, &[b'x'; 7_232]);
    assert_eq!(
        events(&mut connection, &last),
        Ok(vec!["data 1 7232".to_owned(), "end 1".to_owned()])
    );
    assert_eq!(connection.capacity(), 1);
    assert_eq!(connection.request(&GET, None), Some(3));
    sent(&mut connection);
    connection.cancel(3);
    assert_eq!(sent(&mut connection), ["3 0 3 00000008"]);
    // A block larger than a frame of 32 KiB goes on in a CONTINUATION frame. `0x00` has a code of 13 bits, so it stays
    // raw.
    let long = [0; 40_000];
    let fields = [
        GET[0],
        GET[1],
        GET[2],
        GET[3],
        (&b"x-long"[..], &long[..], Indexing::Without),
    ];
    assert_eq!(connection.request(&fields, None), Some(5));
    let heads: Vec<String> = (sent(&mut connection).iter())
        .map(|frame| frame.splitn(4, ' ').take(3).collect::<Vec<_>>().join(" "))
        .collect();
    assert_eq!(heads, ["1 1 5", "9 4 5"]);
}

/// Contract (RFC 9113, Section 4.2): the advertised 64 KiB limit permits a full frame.
/// Whole and fragmented reads preserve each body byte and end the response once. Catches a receive check that keeps
/// the old 16 KiB limit, or loses bytes across a frame boundary. Oracle: one literal 65,536-byte response with a
/// repeated sequence from 0 through 255, and the exact event sequence of RFC 9113.
#[test]
fn a_frame_at_the_receive_limit_preserves_each_body_byte() {
    let body: Vec<u8> = (0..=255).cycle().take(65_536).collect();
    let mut server = frame(0x1, 0x4, 1, &head(0x88, "65536"));
    server.extend(frame(0x0, 0x1, 1, &body));
    for chunk in [1, 9, 16_384, 65_545] {
        let mut connection = settled(
            Config {
                stream_window: 65_536,
                ..CONFIG
            },
            &[],
        );
        assert_eq!(connection.request(&GET, None), Some(1));
        sent(&mut connection);
        let (mut received, mut observed) = (Vec::new(), Vec::new());
        for bytes in server.chunks(chunk) {
            connection
                .receive(bytes, &mut |event| {
                    if let Event::Data { bytes, .. } = &event {
                        received.extend_from_slice(bytes);
                    }
                    observed.push(text(&event));
                })
                .unwrap();
        }
        assert_eq!(received, body);
        assert_eq!(
            observed,
            ["head 1 200 [\"content-length: 65536\"]", "data 1 65536", "end 1"]
        );
    }
}

/// What `server` makes a settled connection with one open stream do: its events, then the frames of subrosa.
fn after(server: &[u8]) -> (Result<Vec<String>, Error>, Vec<String>) {
    let mut connection = settled(CONFIG, &[]);
    assert_eq!(connection.request(&GET, None), Some(1));
    sent(&mut connection);
    let events = events(&mut connection, server);
    (events, sent(&mut connection))
}

/// Contract (RFC 9113, Sections 4.2, 5.1, 5.4, 6, 6.10, 8.1, and 8.1.1): connection-rule violations terminate with the
/// corresponding error code. GOAWAY names no stream. The connection accepts no further bytes. A response that breaks a
/// rule of a message resets its stream with `PROTOCOL_ERROR` and tells the consumer, and the connection goes on. An
/// informational head gives no event. Catches missing checks, incorrect codes, and connection errors replacing stream
/// errors. Catches accepted body lengths differing from `content-length` and 1xx heads delivered as final responses.
/// 204 and 304 responses have no bodies regardless of `content-length`. Trailers with END_STREAM end responses.
/// HEADERS padding and priority data belong to neither body nor header block. Also catches unchecked send windows
/// above 2^31-1, oversized header blocks, and connection windows guarded only by stream windows. Catches DATA or a
/// WINDOW_UPDATE on the next stream taken as a closed stream, and a CONTINUATION of another stream. Catches a second
/// `:status`, trailers or a 1xx head with no END_STREAM check, and a signed `content-length`. A header block of exactly
/// SETTINGS_MAX_HEADER_LIST_SIZE, and windows of exactly 2^31-1, pass. Oracle: the rules and codes of RFC 9113 and RFC
/// 9110, Section 8.6, applied by hand to each frame. The full block is 65,535 table size updates to 0, then `88`.
#[test]
fn each_broken_rule_ends_the_connection_or_the_stream() {
    let mut first = Connection::new(CONFIG);
    let error = events(&mut first, &frame(0x6, 0, 0, b"pingpong")).unwrap_err();
    assert_eq!(error.code, code::PROTOCOL_ERROR);
    assert_eq!(
        sent(&mut first).last().map(String::as_str),
        Some("7 0 0 0000000000000001")
    );
    assert_eq!(events(&mut first, &settings(&[])), Err(error));
    // A first fragment of the whole bound, then one byte more.
    let mut huge = frame(0x1, 0, 1, &[0; 65_536]);
    huge.extend(frame(0x9, 0x4, 1, &[0]));
    let connection_errors: [(Vec<u8>, u32); 23] = [
        (vec![1, 0, 1, 0, 0, 0, 0, 0, 1], code::FRAME_SIZE_ERROR),
        (frame(0x5, 0x4, 1, &[0, 0, 0, 2, 0x88]), code::PROTOCOL_ERROR),
        (settings(&[(0x2, 1)]), code::PROTOCOL_ERROR),
        (settings(&[(0x5, 16_383)]), code::PROTOCOL_ERROR),
        (settings(&[(0x4, 1 << 31)]), code::FLOW_CONTROL_ERROR),
        (frame(0x4, 0, 0, &[0; 5]), code::FRAME_SIZE_ERROR),
        (frame(0x6, 0, 0, b"ping"), code::FRAME_SIZE_ERROR),
        (frame(0x1, 0x4, 3, &[0x88]), code::PROTOCOL_ERROR),
        (
            [frame(0x1, 0, 1, &[0x88]), frame(0x6, 0, 0, b"pingpong")].concat(),
            code::PROTOCOL_ERROR,
        ),
        (frame(0x1, 0x4, 1, &[0x80]), code::COMPRESSION_ERROR),
        (frame(0x8, 0, 0, &[0; 4]), code::PROTOCOL_ERROR),
        (frame(0x0, 0, 0, b"x"), code::PROTOCOL_ERROR),
        // Stream 3 is the next stream, so it is idle.
        (frame(0x0, 0, 3, b"x"), code::PROTOCOL_ERROR),
        (frame(0x8, 0, 3, &[0, 0, 0, 1]), code::PROTOCOL_ERROR),
        (frame(0x9, 0x4, 1, &[0x88]), code::PROTOCOL_ERROR),
        (
            [frame(0x1, 0, 1, &[0x88]), frame(0x9, 0x4, 3, &[])].concat(),
            code::PROTOCOL_ERROR,
        ),
        (frame(0x0, 0x8, 1, &[10, 1, 2]), code::PROTOCOL_ERROR),
        // 65535 + 0x7fff0001 is 2^31, one past the largest window.
        (frame(0x8, 0, 0, &[0x7f, 0xff, 0x00, 0x01]), code::FLOW_CONTROL_ERROR),
        // After 1 more byte for stream 1, a larger initial window brings its window to 2^31.
        (
            [frame(0x8, 0, 1, &[0, 0, 0, 1]), settings(&[(0x4, (1 << 31) - 1)])].concat(),
            code::FLOW_CONTROL_ERROR,
        ),
        (frame(0x3, 0, 3, &[0, 0, 0, 8]), code::PROTOCOL_ERROR),
        (frame(0x3, 0, 1, &[0, 0, 8]), code::FRAME_SIZE_ERROR),
        (frame(0x7, 0, 0, &[0, 0, 0, 1]), code::FRAME_SIZE_ERROR),
        (huge, code::ENHANCE_YOUR_CALM),
    ];
    for (server, expected) in connection_errors {
        let (events, frames) = after(&server);
        assert_eq!(events.map_err(|error| error.code), Err(expected), "{frames:?}");
        assert_eq!(frames.last(), Some(&format!("7 0 0 00000000{expected:08x}")));
    }
    // A stream window of 32768 takes two full frames and no more byte.
    let mut flood = frame(0x1, 0x4, 1, &head(0x88, "40000"));
    flood.extend(frame(0x0, 0, 1, &[0; 16_384]).repeat(2));
    flood.extend(frame(0x0, 0, 1, &[0]));
    assert_eq!(
        after(&flood).0.map_err(|error| error.code),
        Err(code::FLOW_CONTROL_ERROR)
    );
    // Streams 1 and 3 fill the connection window of 65536, so one byte of stream 5 passes it.
    let mut connection = settled(CONFIG, &[]);
    let opened: Vec<Option<u32>> = (0..3).map(|_| connection.request(&GET, None)).collect();
    assert_eq!(opened, [Some(1), Some(3), Some(5)]);
    let mut server = Vec::new();
    for stream in [1, 3, 5] {
        server.extend(frame(0x1, 0x4, stream, &head(0x88, "40000")));
    }
    for stream in [1, 3] {
        server.extend(frame(0x0, 0, stream, &[0; 16_384]).repeat(2));
    }
    server.extend(frame(0x0, 0, 5, &[0]));
    assert_eq!(
        events(&mut connection, &server).map_err(|error| error.code),
        Err(code::FLOW_CONTROL_ERROR)
    );

    let five = "head 1 200 [\"content-length: 5\"]";
    let stream_errors: [(Vec<u8>, &[&str]); 13] = [
        (frame(0x1, 0x4, 1, &[0x88, 0x00, 0x01, b'X', 0x01, b'y']), &[]),
        // `:status` 200, then `:status` 204.
        (frame(0x1, 0x4, 1, &[0x88, 0x89]), &[]),
        // Trailers with no END_STREAM.
        (
            [
                frame(0x1, 0x4, 1, &head(0x88, "2")),
                frame(0x0, 0, 1, b"ok"),
                frame(0x1, 0x4, 1, &[0x00, 0x01, b'x', 0x01, b'y']),
            ]
            .concat(),
            &["head 1 200 [\"content-length: 2\"]", "data 1 2"],
        ),
        // `103` with END_STREAM.
        (frame(0x1, 0x5, 1, &[0x48, 0x03, b'1', b'0', b'3']), &[]),
        (frame(0x1, 0x4, 1, &head(0x88, "+5")), &[]),
        (frame(0x0, 0, 1, b"early"), &[]),
        // The 7 bytes pass the length at once, so the consumer gets none of them.
        (
            [frame(0x1, 0x4, 1, &head(0x88, "5")), frame(0x0, 0, 1, b"toolong")].concat(),
            &[five],
        ),
        (
            [frame(0x1, 0x4, 1, &head(0x88, "5")), frame(0x0, 0x1, 1, b"shy")].concat(),
            &[five, "data 1 3"],
        ),
        (frame(0x1, 0x4, 1, &[0x0f, 0x0d, 0x01, b'5']), &[]),
        (frame(0x1, 0x4, 1, &head(0x88, "5x")), &[]),
        (frame(0x8, 0, 1, &[0; 4]), &[]),
        (frame(0x2, 0, 1, &[0; 4]), &[]),
        (
            [settings(&[(0x4, (1 << 31) - 1)]), frame(0x8, 0, 1, &[0, 0, 0, 1])].concat(),
            &[],
        ),
    ];
    for (server, before) in stream_errors {
        let (events, frames) = after(&server);
        let mut expected: Vec<String> = before.iter().map(|&event| event.to_owned()).collect();
        expected.push("reset 1 1".to_owned());
        assert_eq!(events, Ok(expected));
        assert_eq!(frames.last().map(String::as_str), Some("3 0 1 00000001"));
    }
    // `103` then `200` (static index 8): the informational head gives no event.
    let early = [
        frame(0x1, 0x4, 1, &[0x48, 0x03, b'1', b'0', b'3']),
        frame(0x1, 0x5, 1, &[0x88]),
    ]
    .concat();
    assert_eq!(
        after(&early).0,
        Ok(vec!["head 1 200 []".to_owned(), "end 1".to_owned()])
    );
    let not_modified = frame(0x1, 0x5, 1, &head(0x8b, "100"));
    assert_eq!(
        after(&not_modified).0,
        Ok(vec![
            "head 1 304 [\"content-length: 100\"]".to_owned(),
            "end 1".to_owned()
        ])
    );
    let two = vec![
        "head 1 200 [\"content-length: 2\"]".to_owned(),
        "data 1 2".to_owned(),
        "end 1".to_owned(),
    ];
    let trailers = [
        frame(0x1, 0x4, 1, &head(0x88, "2")),
        frame(0x0, 0, 1, b"ok"),
        frame(0x1, 0x5, 1, &[0x00, 0x01, b'x', 0x01, b'y']),
    ];
    assert_eq!(after(&trailers.concat()).0, Ok(two.clone()));
    let padded = [
        frame(0x1, 0x4, 1, &head(0x88, "2")),
        frame(0x0, 0x9, 1, &[3, b'o', b'k', 0, 0, 0]),
    ];
    assert_eq!(after(&padded.concat()).0, Ok(two));
    let prioritized = frame(0x1, 0x25, 1, &[0, 0, 0, 0, 16, 0x88]);
    assert_eq!(
        after(&prioritized).0,
        Ok(vec!["head 1 200 []".to_owned(), "end 1".to_owned()])
    );
    let full = frame(0x1, 0x5, 1, &[[0x20; 65_535].as_slice(), &[0x88]].concat());
    assert_eq!(after(&full).0, Ok(vec!["head 1 200 []".to_owned(), "end 1".to_owned()]));
    // 65535 + 0x7fff0000 is 2^31-1, for the connection and for stream 1.
    let widest = [
        frame(0x8, 0, 0, &[0x7f, 0xff, 0, 0]),
        frame(0x8, 0, 1, &[0x7f, 0xff, 0, 0]),
    ];
    assert_eq!(after(&widest.concat()).0, Ok(Vec::new()));
}

/// Contract (RFC 9113, Sections 5.4.1, 6.4, and 6.8): GOAWAY refuses streams above its last stream, permitting safe
/// retries. Opens no new streams. Earlier streams complete. Cancellation resets streams with `CANCEL` and refunds
/// consumer-held bytes. Later DATA for that stream causes no error and also refunds its bytes. A count for a closed
/// stream changes nothing. A stream that the server resets ends with its code. Catches endless refused streams,
/// requests after GOAWAY, closed windows after cancellation or late frames, double-counted releases, and late frames
/// treated as errors. A table size of the server reaches the encoder, so the next block starts with its update.
/// Oracle: the frames and windows derived by hand from RFC 9113, and the update `20` (0) from RFC 7541, Section 6.3.
#[test]
fn goaway_refuses_and_a_cancel_gives_its_window_back() {
    let mut connection = settled(CONFIG, &[(0x1, 0)]);
    assert_eq!(
        (connection.request(&GET, None), connection.request(&GET, None)),
        (Some(1), Some(3))
    );
    assert!(sent(&mut connection)[0].starts_with("1 5 1 20"));
    let goaway = frame(0x7, 0, 0, &[0, 0, 0, 1, 0, 0, 0, 0]);
    assert_eq!(
        events(&mut connection, &goaway),
        Ok(vec!["goaway 1 0".to_owned(), "reset 3 7".to_owned()])
    );
    assert_eq!((connection.capacity(), connection.request(&GET, None)), (0, None));
    let complete = frame(0x1, 0x5, 1, &head(0x88, "0"));
    assert_eq!(
        events(&mut connection, &complete),
        Ok(vec![
            "head 1 200 [\"content-length: 0\"]".to_owned(),
            "end 1".to_owned()
        ])
    );

    let mut connection = settled(CONFIG, &[]);
    assert_eq!(connection.request(&GET, None), Some(1));
    let mut server = frame(0x1, 0x4, 1, &head(0x88, "40000"));
    server.extend(frame(0x0, 0, 1, &[0; 16_384]));
    server.extend(frame(0x0, 0, 1, &[0; 16_000]));
    assert_eq!(
        events(&mut connection, &server),
        Ok(vec![
            "head 1 200 [\"content-length: 40000\"]".to_owned(),
            "data 1 16384".to_owned(),
            "data 1 16000".to_owned(),
        ])
    );
    sent(&mut connection);
    connection.consumed(1, 8192);
    connection.cancel(1);
    // Consumption and cancellation together return 32384 bytes: under half of the connection window.
    assert_eq!(sent(&mut connection), ["3 0 1 00000008"]);
    connection.consumed(1, 16_384);
    assert_eq!(sent(&mut connection), Vec::<String>::new());
    // A late frame of 384 bytes brings the bytes back to 32768.
    assert_eq!(events(&mut connection, &frame(0x0, 0, 1, &[0; 384])), Ok(Vec::new()));
    assert_eq!(sent(&mut connection), ["8 0 0 00008000"]);
    assert_eq!(connection.request(&GET, None), Some(3));
    sent(&mut connection);
    let reset = frame(0x3, 0, 3, &code::REFUSED_STREAM.to_be_bytes());
    assert_eq!(events(&mut connection, &reset), Ok(vec!["reset 3 7".to_owned()]));
}

/// Contract (RFC 9113, Section 6.9): padding returns stream and connection credit without a body read.
/// Catches padding retained at the connection level or stream credit that waits for a consumer of an empty body.
/// Oracle: 64 padding frames take 16,384 bytes. Another 64 take the connection threshold to 32,768 bytes.
#[test]
fn padding_returns_credit_without_a_body_read() {
    let mut connection = settled(CONFIG, &[]);
    assert_eq!(connection.request(&GET, None), Some(1));
    sent(&mut connection);
    assert_eq!(
        events(&mut connection, &frame(0x1, 0x4, 1, &head(0x88, "0"))),
        Ok(vec!["head 1 200 [\"content-length: 0\"]".to_owned()])
    );
    let mut padding = [0; 256];
    padding[0] = 255;
    for _ in 0..128 {
        assert_eq!(events(&mut connection, &frame(0x0, 0x8, 1, &padding)), Ok(Vec::new()));
    }
    assert_eq!(
        sent(&mut connection),
        ["8 0 1 00004000", "8 0 0 00008000", "8 0 1 00004000"]
    );
    connection.cancel(1);
    assert_eq!(sent(&mut connection), ["3 0 1 00000008"]);
}

/// Contract (RFC 9113, Sections 5.2 and 8.1.1): discarded DATA returns its connection credit after a stream error.
/// Catches a current frame omitted from the held bytes when its content length fails.
/// Oracle: 32,768 discarded body bytes reach exactly half of the configured connection window.
#[test]
fn a_refused_body_returns_the_current_frames_credit() {
    let mut connection = settled(CONFIG, &[]);
    assert_eq!(connection.request(&GET, None), Some(1));
    sent(&mut connection);
    assert_eq!(
        events(&mut connection, &frame(0x1, 0x4, 1, &head(0x88, "0"))),
        Ok(vec!["head 1 200 [\"content-length: 0\"]".to_owned()])
    );
    assert_eq!(
        events(&mut connection, &frame(0x0, 0, 1, &[0; 32768])),
        Ok(vec!["reset 1 1".to_owned()])
    );
    assert_eq!(sent(&mut connection), ["8 0 0 00008000", "3 0 1 00000001"]);
}

/// Contract (RFC 9113): reads a real server session with three responses on one connection. Interleaved DATA frames
/// carry bodies under a 16,384-byte stream window. Whole-session reads and pieces of 1, 7, or 1,000 bytes yield each
/// stream's head, `content-length` body, and end. Windows remain open when consumers take bytes after each piece.
/// Catches frames truncated at read boundaries, bodies assigned to incorrect streams, and late window updates that
/// servers exceed. Catches decoder defects reached by nghttpx fields. Oracle: the SHA-256 of each body as curl
/// fetched it (`tests/fixtures/h2/SOURCE.md`).
#[test]
fn a_session_of_a_real_server_replays_to_its_bodies() {
    let recorded = include_bytes!("../../../../tests/fixtures/h2/nghttp2-org.bin");
    let config = Config {
        stream_window: 16_384,
        connection_window: 65_535,
        header_list: 1 << 16,
    };
    // Each read of the session: its length in 4 bytes, then its bytes. The server sent a read only after subrosa took the
    // read before it, so a piece never holds two reads.
    let mut reads = Vec::new();
    let mut rest = &recorded[..];
    while let Some((length, tail)) = rest.split_first_chunk::<4>() {
        let (read, tail) = tail.split_at(u32::from_be_bytes(*length) as usize);
        reads.push(read);
        rest = tail;
    }
    assert_eq!(reads.len(), 35);
    for size in [1, 7, 1_000, 1 << 16] {
        let mut connection = Connection::new(config);
        for path in ["/", "/stylesheets/screen.css", "/documentation/"] {
            let fields: [(&[u8], &[u8], Indexing); 5] = [
                (b":method", b"GET", Indexing::Incremental),
                (b":scheme", b"http", Indexing::Incremental),
                (b":authority", b"nghttp2.org", Indexing::Incremental),
                (b":path", path.as_bytes(), Indexing::Without),
                (b"user-agent", b"ts", Indexing::Incremental),
            ];
            connection.request(&fields, None).unwrap();
        }
        let (mut bodies, mut ends) = (vec![Vec::new(); 3], Vec::new());
        for chunk in reads.iter().flat_map(|read| read.chunks(size)) {
            let mut taken = Vec::new();
            connection
                .receive(chunk, &mut |event| match event {
                    Event::Head { stream, status, fields } => {
                        assert_eq!(
                            (status, fields.get(b"server")),
                            (200, Some(&b"nghttpx"[..])),
                            "{stream}"
                        );
                    }
                    Event::Data { stream, bytes } => {
                        bodies[stream as usize / 2].extend_from_slice(bytes);
                        taken.push((stream, bytes.len() as u64));
                    }
                    Event::End { stream } => ends.push(stream),
                    other => panic!("{}", text(&other)),
                })
                .unwrap();
            for (stream, count) in taken {
                connection.consumed(stream, count);
            }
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
        assert_eq!(ends, [1, 3, 5]);
    }
}

/// Contract (RFC 9113, Sections 5.1, 6.1, 6.9, and 8.1): a request with a body sends
/// HEADERS with no END_STREAM, then DATA frames of at most 16 KiB in each transmit. Each frame stays within the send
/// window of its stream and of the connection, and the rest goes after a WINDOW_UPDATE of the server. The last frame
/// has END_STREAM, and the frames hold the body whole. A body of 0 bytes is one empty DATA frame with END_STREAM. A
/// response that ends before its body went out resets the stream with CANCEL, and no more DATA goes. Catches a frame
/// past a window, a body with no END_STREAM, a body cut or sent twice, and a body that goes on after its response.
/// Oracle: the windows by hand: the stream takes 65,536 bytes, and the connection takes 65,535 until its update, so
/// 204,800 bytes go as 3 frames of 16,384 and one of 16,383, then one byte, then 8 frames of 16,384 and one of 8,192.
#[test]
fn a_request_body_goes_out_within_each_window() {
    let mut connection = settled(CONFIG, &[(0x4, 65_536)]);
    let mut put = GET;
    put[0] = (b":method", b"PUT", Indexing::Incremental);
    let body: Vec<u8> = (0..=255).cycle().take(204_800).collect();
    assert_eq!(connection.request(&put, Some(Arc::from(body.as_slice()))), Some(1));
    let mut received = Vec::new();
    // The DATA frames of each transmit until the windows hold it, as `flags length`, after its HEADERS.
    let mut drain = |connection: &mut Connection| {
        let mut data = Vec::new();
        loop {
            let frames = frames(connection);
            if frames.is_empty() {
                return data;
            }
            for (kind, flags, stream, payload) in frames {
                if kind == 0x1 {
                    assert_eq!((flags, stream), (0x4, 1));
                    continue;
                }
                assert_eq!((kind, stream), (0x0, 1));
                data.push(format!("{flags} {}", payload.len()));
                received.extend(payload);
            }
        }
    };
    let full = || "0 16384".to_owned();
    assert_eq!(drain(&mut connection), [full(), full(), full(), "0 16383".to_owned()]);
    assert_eq!(
        events(&mut connection, &frame(0x8, 0, 0, &200_000u32.to_be_bytes())),
        Ok(Vec::new())
    );
    assert_eq!(drain(&mut connection), ["0 1"]);
    assert_eq!(
        events(&mut connection, &frame(0x8, 0, 1, &139_264u32.to_be_bytes())),
        Ok(Vec::new())
    );
    let mut rest = vec![full(); 8];
    rest.push("1 8192".to_owned());
    assert_eq!(drain(&mut connection), rest);
    assert!(received == body);
    assert_eq!(connection.request(&put, Some(Arc::from(Vec::new()))), Some(3));
    let empty: Vec<(u8, u8, u32, usize)> = (frames(&mut connection).into_iter())
        .map(|(kind, flags, stream, payload)| (kind, flags, stream, payload.len()))
        .collect();
    let (headers, data) = (empty[0], &empty[1..]);
    assert_eq!(
        ((headers.0, headers.1, headers.2), data),
        ((0x1, 0x4, 3), &[(0x0, 0x1, 3, 0)][..])
    );
    // The server answers stream 5 whole after its first part, so the rest of its body stays.
    assert_eq!(connection.request(&put, Some(Arc::from(body))), Some(5));
    assert_eq!(frames(&mut connection).len(), 2);
    let answered = frame(0x1, 0x5, 5, &head(0x88, "0"));
    assert_eq!(
        events(&mut connection, &answered),
        Ok(vec![
            "head 5 200 [\"content-length: 0\"]".to_owned(),
            "end 5".to_owned()
        ])
    );
    assert_eq!(sent(&mut connection), ["3 0 5 00000008"]);
}
