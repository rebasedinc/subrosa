use std::sync::Arc;

use super::{Connection, Error, Event, Payload};

/// The request head of `GET http://<authority>/<path>`.
fn get<'a>(authority: &'a [u8], path: &'a [u8]) -> [(&'a [u8], &'a [u8]); 5] {
    [
        (b":method", b"GET"),
        (b":scheme", b"http"),
        (b":authority", authority),
        (b":path", path),
        (b"user-agent", b"sr"),
    ]
}

/// A connection with room for each head of these tests.
fn client() -> Connection {
    Connection::new(1 << 16).unwrap()
}

/// The rule of the error of `result`.
fn rule<T>(result: Result<T, Error>) -> Result<T, &'static str> {
    result.map_err(|error| error.rule)
}

/// The events of `bytes` as text, with each run of body bytes as one count, or the error.
fn events(connection: &mut Connection, bytes: &[u8]) -> Result<Vec<String>, Error> {
    let mut events: Vec<String> = Vec::new();
    connection.receive(bytes, &mut |event| push(&mut events, &event))?;
    Ok(events)
}

fn push(events: &mut Vec<String>, event: &Event<'_>) {
    match event {
        Event::Head { status, fields } => {
            let fields: Vec<String> = (fields.iter())
                .map(|(name, value)| format!("{}: {}", String::from_utf8_lossy(name), String::from_utf8_lossy(value)))
                .collect();
            events.push(format!("head {status} {fields:?}"));
        }
        Event::Data(bytes) => match events
            .last_mut()
            .and_then(|last| last.strip_prefix("data ").map(str::to_owned))
        {
            Some(count) => {
                *events.last_mut().unwrap() = format!("data {}", count.parse::<usize>().unwrap() + bytes.len())
            }
            None => events.push(format!("data {}", bytes.len())),
        },
        Event::End => events.push("end".to_owned()),
    }
}

/// Contract (RFC 9112): the engine reads two responses that a real server sent on one connection, with
/// `content-length` (nghttpx) and with chunks (example.com). Reads whole responses or pieces of 1, 7, or 1,000 bytes.
/// Each yields its head, body, and end, then leaves the connection idle. Catches split heads or chunk lines,
/// incorrect chunk sizes, early or late body ends, and lost keep-alive connections. Oracle: the SHA-256 of each body
/// as curl fetched it (`tests/fixtures/h1/SOURCE.md`).
#[test]
fn sessions_of_real_servers_replay_to_their_bodies() {
    let nghttp2 = include_bytes!("../../../../tests/fixtures/h1/nghttp2-org.bin");
    let example = include_bytes!("../../../../tests/fixtures/h1/example-com.bin");
    let index = "347857cd908d19b1bcd03b67253b738f0ce9f3423af39e380527e6428aaf5ba7";
    let css = "80d4404b834c034238ac2e3caeb3a6f24dd093432fd13c5f0e64da9b0d9334bb";
    let page = "25ddf2c883e0d1958ea971d279a7e4f0fd446724ee3db7db19dadabd4a62e484";
    // The server sent the second response only after the second request: at offsets 6894 and 933.
    // Each session: its bytes, where its second response starts, the host, the paths, and the digests of the bodies.
    type Session<'a> = (&'a [u8], usize, &'a [u8], [&'a [u8]; 2], [&'a str; 2]);
    let sessions: [Session<'_>; 2] = [
        (
            nghttp2,
            6_894,
            b"nghttp2.org",
            [b"/", b"/stylesheets/screen.css"],
            [index, css],
        ),
        (example, 933, b"example.com", [b"/", b"/"], [page, page]),
    ];
    for (recorded, split, host, paths, digests) in sessions {
        let responses = recorded.split_at(split);
        for size in [1, 7, 1_000, recorded.len()] {
            let mut connection = client();
            let mut bodies = Vec::new();
            for (path, response) in paths.into_iter().zip([responses.0, responses.1]) {
                connection.request(&get(host, path), None).unwrap();
                let (mut body, mut events) = (Vec::new(), Vec::new());
                for piece in response.chunks(size) {
                    connection
                        .receive(piece, &mut |event| {
                            if let Event::Data(bytes) = event {
                                body.extend_from_slice(bytes);
                            }
                            push(&mut events, &event);
                        })
                        .unwrap();
                }
                let head = events
                    .first()
                    .map(|event| event.get(..8).unwrap_or_default().to_owned());
                assert_eq!(
                    (head.as_deref(), events.last().map(String::as_str)),
                    (Some("head 200"), Some("end"))
                );
                assert!(connection.idle());
                bodies.push(crate::digest::Sha256::of(&body).hex().digits(64).to_owned());
            }
            assert_eq!(bodies, digests, "reads of {size}");
        }
    }
}

/// Contract (RFC 9112, Sections 3, 6, 9.3, and 9.5): a request is its request line,
/// `host`, each other field, and an empty line, with no pseudo-field. A body gives its `content-length` in the head,
/// and its bytes follow, 16 KiB in each transmit. A `PUT` with no body gives `content-length: 0`. A response that ends
/// before the body went out closes the connection, and the rest of the body stays. Second requests wait for first
/// responses. Fields containing CR, LF, or NUL never leave. Unsolicited response bytes close the connection. Catches
/// incorrect request lines or `host`, transmitted pseudo-fields, and pipelining. Catches a `content-length` after the
/// empty line, a `PUT` with no length, which a server can refuse, a body cut or sent whole in one transmit, and a body
/// that goes on after its response. Catches request-splitting fields (request smuggling) and responses without
/// requests. Oracle: the request bytes derived by hand from RFC 9112, and 40,000 bytes as 16,384, 16,384, and 7,232.
#[test]
fn a_request_is_one_head_and_waits_for_its_response() {
    let mut connection = client();
    connection.request(&get(b"example.com", b"/a?b"), None).unwrap();
    let mut out = Vec::new();
    connection.transmit(&mut out);
    assert_eq!(out, b"GET /a?b HTTP/1.1\r\nhost: example.com\r\nuser-agent: sr\r\n\r\n");
    let flight = "a request needs an idle connection";
    assert_eq!(rule(connection.request(&get(b"example.com", b"/"), None)), Err(flight));
    let mut fresh = client();
    let split = "a value of the request holds a byte that HTTP does not allow";
    let mut field = get(b"example.com", b"/");
    field[4].1 = b"sr\r\nx: y";
    for fields in [get(b"example.com", b"/\r\nx: y"), get(b"a.b\r\nx: y", b"/"), field] {
        assert_eq!(rule(fresh.request(&fields, None)), Err(split));
    }
    assert!(fresh.idle());
    let unasked = "the server sent bytes with no request";
    assert_eq!(rule(events(&mut fresh, b"HTTP/1.1 200 OK\r\n\r\n")), Err(unasked));
    let put: [(&[u8], &[u8]); 3] = [
        (b":method", b"PUT"),
        (b":authority", b"example.com"),
        (b":path", b"/new"),
    ];
    let head = b"PUT /new HTTP/1.1\r\nhost: example.com\r\ncontent-length: 40000\r\n\r\n";
    let body: Vec<u8> = (0..=255).cycle().take(40_000).collect();
    let payload = |bytes: &[u8]| Some(Payload::from(Arc::from(bytes)));
    let mut sending = client();
    sending.request(&put, payload(&body)).unwrap();
    let (mut out, mut counts) = (Vec::new(), Vec::new());
    for _ in 0..4 {
        let mut part = Vec::new();
        counts.push(sending.transmit(&mut part));
        out.extend(part);
    }
    assert_eq!(counts, [16_384, 16_384, 7_232, 0]);
    assert_eq!(out, [&head[..], &body].concat());
    let mut empty = client();
    empty.request(&put, None).unwrap();
    let mut out = Vec::new();
    empty.transmit(&mut out);
    assert_eq!(
        out,
        b"PUT /new HTTP/1.1\r\nhost: example.com\r\ncontent-length: 0\r\n\r\n"
    );
    // The server refuses the body after its first part.
    let mut refused = client();
    refused.request(&put, payload(&body)).unwrap();
    refused.transmit(&mut Vec::new());
    let answer = b"HTTP/1.1 413 Content Too Large\r\ncontent-length: 0\r\n\r\n";
    assert_eq!(
        events(&mut refused, answer),
        Ok(vec!["head 413 [\"content-length: 0\"]".to_owned(), "end".to_owned()])
    );
    assert_eq!((refused.transmit(&mut Vec::new()), refused.idle()), (0, false));
}

/// Contract (RFC 9112, Sections 6.3 and 9.3): a body ends at its `content-length`, at its last chunk, or at the close of
/// the connection. Transfer-Encoding overrides Content-Length, and the connection then closes. Equal `content-length`
/// values are one. A 1xx head gives no event, and a 304 has no body. A response names its fields in lower case, and the
/// connection is idle after it only when it stays open. A response that breaks a rule, a head one byte over its bound,
/// and a close inside a body are errors that stay. A 2xx to CONNECT opens a tunnel whose bytes follow its head. Catches
/// a body that never ends or ends early, a cut body that looks complete, and a connection used again after its server
/// closes it. Oracle: the rules of RFC 9112, applied by hand to each response.
#[test]
fn each_response_ends_as_its_framing_says() {
    let ok = |extra: &str, body: &str| format!("HTTP/1.1 200 OK\r\n{extra}\r\n{body}");
    // The events of each response with its close, and whether the connection is idle before the close.
    let cases: [(String, &[&str], bool); 10] = [
        (
            ok("Content-Length: 5\r\n", "hello"),
            &["head 200 [\"content-length: 5\"]", "data 5", "end"],
            true,
        ),
        (
            ok("Content-Length: 5\r\nContent-Length: 5\r\n", "hello"),
            &[
                "head 200 [\"content-length: 5\", \"content-length: 5\"]",
                "data 5",
                "end",
            ],
            true,
        ),
        (
            ok("Content-Length: 5, 5\r\n", "hello"),
            &["head 200 [\"content-length: 5, 5\"]", "data 5", "end"],
            true,
        ),
        (
            ok(
                "Transfer-Encoding: chunked\r\n",
                "5;ext=1\r\nhello\r\n3\r\nabc\r\n0\r\nx-t: 1\r\n\r\n",
            ),
            &["head 200 [\"transfer-encoding: chunked\"]", "data 8", "end"],
            true,
        ),
        (
            ok(
                "Content-Length: 99\r\nTransfer-Encoding: chunked\r\n",
                "2\r\nok\r\n0\r\n\r\n",
            ),
            &[
                "head 200 [\"content-length: 99\", \"transfer-encoding: chunked\"]",
                "data 2",
                "end",
            ],
            false,
        ),
        (
            "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 304 Not Modified\r\ncontent-length: 100\r\n\r\n".to_owned(),
            &["head 304 [\"content-length: 100\"]", "end"],
            true,
        ),
        (ok("", "abc"), &["head 200 []", "data 3", "end"], false),
        (
            ok("Connection: close\r\ncontent-length: 1\r\n", "x"),
            &[
                "head 200 [\"connection: close\", \"content-length: 1\"]",
                "data 1",
                "end",
            ],
            false,
        ),
        (
            "HTTP/1.0 200 OK\r\ncontent-length: 1\r\n\r\nx".to_owned(),
            &["head 200 [\"content-length: 1\"]", "data 1", "end"],
            false,
        ),
        (
            "HTTP/1.0 200 OK\r\nConnection: keep-alive\r\ncontent-length: 1\r\n\r\nx".to_owned(),
            &[
                "head 200 [\"connection: keep-alive\", \"content-length: 1\"]",
                "data 1",
                "end",
            ],
            true,
        ),
    ];
    for (response, expected, idle) in cases {
        let mut connection = client();
        connection.request(&get(b"example.com", b"/"), None).unwrap();
        let mut seen = events(&mut connection, response.as_bytes()).unwrap();
        assert_eq!(connection.idle(), idle, "{response:?}");
        assert_eq!(connection.closed(&mut |event| push(&mut seen, &event)), Ok(()));
        assert_eq!(seen, expected, "{response:?}");
    }
    let head = |fill: usize| ok(&format!("x-long: {}\r\n", "a".repeat(fill)), "");
    let broken = [
        (
            ok("content-length: 5\r\n", "hel"),
            "the response body ended before its end",
        ),
        (
            ok("Transfer-Encoding: chunked\r\n", "5\r\nhello\r\n"),
            "the response body ended before its end",
        ),
        (
            ok("content-length: 1\r\ncontent-length: 2\r\n", "x"),
            "the body framing is not clear",
        ),
        (String::new(), "the connection closed before the response"),
        // 17 + 46 + 2 bytes: one byte over the bound of 64.
        (head(36), "the head is longer than its limit"),
    ];
    for (response, expected) in broken {
        let mut connection = Connection::new(64).unwrap();
        connection.request(&get(b"example.com", b"/"), None).unwrap();
        let read = events(&mut connection, response.as_bytes()).map(drop);
        let closed = connection.closed(&mut |event| assert_ne!(event, Event::End, "{response:?}"));
        assert_eq!(rule(read.and(closed)), Err(expected), "{response:?}");
        assert_eq!(rule(connection.closed(&mut |_| {})), Err(expected), "{response:?}");
        assert!(!connection.idle());
    }
    let mut exact = Connection::new(64).unwrap();
    exact.request(&get(b"example.com", b"/"), None).unwrap();
    assert_eq!(
        events(&mut exact, head(35).as_bytes()),
        Ok(vec![format!("head 200 [\"x-long: {}\"]", "a".repeat(35))])
    );
    let mut proxy = client();
    let connect: [(&[u8], &[u8]); 3] = [
        (b":method", b"CONNECT"),
        (b":authority", b"a.b:443"),
        (b":path", b"a.b:443"),
    ];
    proxy.request(&connect, None).unwrap();
    let mut out = Vec::new();
    proxy.transmit(&mut out);
    assert_eq!(out, b"CONNECT a.b:443 HTTP/1.1\r\nhost: a.b:443\r\n\r\n");
    let tunnel = events(&mut proxy, b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n\x16\x03\x03");
    assert_eq!(
        tunnel,
        Ok(vec!["head 200 [\"content-length: 0\"]".to_owned(), "data 3".to_owned()])
    );
}
