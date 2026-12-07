use std::sync::Arc;

use super::{Connection, Error, Event};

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
            let mut connection = Connection::new(1 << 16);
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
    let mut connection = Connection::new(1 << 16);
    connection.request(&get(b"example.com", b"/a?b"), None).unwrap();
    let mut out = Vec::new();
    connection.transmit(&mut out);
    assert_eq!(out, b"GET /a?b HTTP/1.1\r\nhost: example.com\r\nuser-agent: sr\r\n\r\n");
    let flight = "a request is in flight, or the connection closed";
    assert_eq!(rule(connection.request(&get(b"example.com", b"/"), None)), Err(flight));
    let mut fresh = Connection::new(1 << 16);
    let split = "a request field holds CR, LF, or NUL";
    assert_eq!(
        rule(fresh.request(&get(b"example.com", b"/\r\nx: y"), None)),
        Err(split)
    );
    assert!(fresh.idle());
    let unasked = "the server sent bytes that no request asked for";
    assert_eq!(rule(events(&mut fresh, b"HTTP/1.1 200 OK\r\n\r\n")), Err(unasked));
    let put: [(&[u8], &[u8]); 3] = [
        (b":method", b"PUT"),
        (b":authority", b"example.com"),
        (b":path", b"/new"),
    ];
    let head = b"PUT /new HTTP/1.1\r\nhost: example.com\r\ncontent-length: 40000\r\n\r\n";
    let body: Vec<u8> = (0..=255).cycle().take(40_000).collect();
    let mut sending = Connection::new(1 << 16);
    sending.request(&put, Some(Arc::from(body.as_slice()))).unwrap();
    let (mut out, mut counts) = (Vec::new(), Vec::new());
    for _ in 0..4 {
        let mut part = Vec::new();
        counts.push(sending.transmit(&mut part));
        out.extend(part);
    }
    assert_eq!(counts, [16_384, 16_384, 7_232, 0]);
    assert_eq!(out, [&head[..], &body].concat());
    let mut empty = Connection::new(1 << 16);
    empty.request(&put, None).unwrap();
    let mut out = Vec::new();
    empty.transmit(&mut out);
    assert_eq!(
        out,
        b"PUT /new HTTP/1.1\r\nhost: example.com\r\ncontent-length: 0\r\n\r\n"
    );
    // The server refuses the body after its first part.
    let mut refused = Connection::new(1 << 16);
    refused.request(&put, Some(Arc::from(body))).unwrap();
    refused.transmit(&mut Vec::new());
    let answer = b"HTTP/1.1 413 Content Too Large\r\ncontent-length: 0\r\n\r\n";
    assert_eq!(
        events(&mut refused, answer),
        Ok(vec!["head 413 [\"content-length: 0\"]".to_owned(), "end".to_owned()])
    );
    assert_eq!((refused.transmit(&mut Vec::new()), refused.idle()), (0, false));
}

/// Contract: bodies end at `content-length`, the final chunk and trailers, or server close. Follows RFC 9112 Sections
/// 4, 5, 6.3, 7.1, 9.3 and RFC 9110 Sections 5.5, 8.6, and 15.2. Each 1xx head, also `100`, gives no event, and a 204
/// or a 304 has no body whatever its `content-length`. Transfer-Encoding overrides Content-Length, and the connection
/// then closes. Only a last coding of chunked frames a body. HTTP/1.1 keeps the connection unless `connection: close`,
/// and HTTP/1.0 keeps it only with `connection: keep-alive`. Framing violations close connections. Rejects
/// conflicting, signed, or non-count `content-length`, a CR in a field value, folded lines, other protocol versions,
/// and upgrades. Rejects non-hex or 16-digit chunk sizes and missing CRLF after chunk data. Rejects a head one byte
/// over its bound, and takes a head of exactly its bound. Rejects bodies truncated by closure. A 2xx to CONNECT opens
/// a tunnel whose bytes follow its head, whatever its `content-length`. Catches tunnels waiting for bodies and missing
/// or misordered framing rules that desynchronize connections (response smuggling). Catches connections retained
/// against version or field requirements. Oracle: the rules of RFC 9112, applied by hand to each response.
#[test]
fn the_framing_rules_of_rfc_9112_end_each_body() {
    let ok = |extra: &str, body: &str| format!("HTTP/1.1 200 OK\r\n{extra}\r\n{body}");
    // The events of each response, then whether the connection is idle after it, or else its end when it closes.
    let cases: [(String, &[&str], bool); 12] = [
        (
            ok("Content-Length: 5\r\n", "hello"),
            &["head 200 [\"content-length: 5\"]", "data 5", "end"],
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
            "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nlink: </a>\r\n\r\nHTTP/1.1 200 OK\r\n\
             content-length: 0\r\n\r\n"
                .to_owned(),
            &["head 200 [\"content-length: 0\"]", "end"],
            true,
        ),
        (
            "HTTP/1.1 304 Not Modified\r\ncontent-length: 100\r\n\r\n".to_owned(),
            &["head 304 [\"content-length: 100\"]", "end"],
            true,
        ),
        (
            "HTTP/1.1 204 No Content\r\n\r\n".to_owned(),
            &["head 204 []", "end"],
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
        (ok("", "abc"), &["head 200 []", "data 3"], false),
        // Chunked is the last coding, so it frames the body.
        (
            ok("Transfer-Encoding: gzip, chunked\r\n", "2\r\nok\r\n0\r\n\r\n"),
            &["head 200 [\"transfer-encoding: gzip, chunked\"]", "data 2", "end"],
            true,
        ),
        (
            ok("Transfer-Encoding: gzip\r\n", "xyz"),
            &["head 200 [\"transfer-encoding: gzip\"]", "data 3"],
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
        (
            ok("Connection: close\r\ncontent-length: 1\r\n", "x"),
            &[
                "head 200 [\"connection: close\", \"content-length: 1\"]",
                "data 1",
                "end",
            ],
            false,
        ),
    ];
    for (response, expected, idle) in cases {
        let mut connection = Connection::new(1 << 16);
        connection.request(&get(b"example.com", b"/"), None).unwrap();
        let mut seen = events(&mut connection, response.as_bytes()).unwrap();
        let expected: Vec<String> = expected.iter().map(|&event| event.to_owned()).collect();
        assert_eq!((&seen, connection.idle()), (&expected, idle), "{response:?}");
        if !idle {
            let mut closed = Vec::new();
            assert_eq!(connection.closed(&mut |event| push(&mut closed, &event)), Ok(()));
            seen.extend(closed);
            assert_eq!(seen.last().map(String::as_str), Some("end"), "{response:?}");
        }
    }
    let broken = [
        (
            ok("content-length: 1\r\ncontent-length: 2\r\n", "x"),
            "two content-length values differ",
        ),
        (ok("content-length: 5x\r\n", "hello"), "a content-length is not a count"),
        (ok("content-length: +5\r\n", "hello"), "a content-length is not a count"),
        (ok("x-a: a\rb\r\n", ""), "a field value holds NUL or CR"),
        (ok("x-a: 1\r\n x-b: 2\r\n", ""), "a field name is not a token"),
        (
            "HTTP/2 200 OK\r\n\r\n".to_owned(),
            "the status line is not `HTTP/1.x NNN`",
        ),
        (
            "HTTP/1.1 101 Switching Protocols\r\n\r\n".to_owned(),
            "the status is out of range, or an upgrade that subrosa did not ask for",
        ),
        (
            ok("Transfer-Encoding: chunked\r\n", "zz\r\n"),
            "a chunk size is not hex digits",
        ),
        (
            ok("Transfer-Encoding: chunked\r\n", "1000000000000000\r\n"),
            "a chunk size is not hex digits",
        ),
        (
            ok("Transfer-Encoding: chunked\r\n", "2\r\nokXY"),
            "the data of a chunk does not end with CRLF",
        ),
        (
            // 17 + 46 + 2 bytes: one byte over the bound of 64.
            ok(&format!("x-long: {}\r\n", "a".repeat(36)), ""),
            "a response head or a line is larger than its bound",
        ),
    ];
    for (response, expected) in broken {
        let mut connection = Connection::new(64);
        connection.request(&get(b"example.com", b"/"), None).unwrap();
        assert_eq!(
            rule(events(&mut connection, response.as_bytes())),
            Err(expected),
            "{response:?}"
        );
        assert!(!connection.idle());
    }
    let mut exact = Connection::new(64);
    exact.request(&get(b"example.com", b"/"), None).unwrap();
    let full = ok(&format!("x-long: {}\r\n", "a".repeat(35)), "");
    assert_eq!(
        events(&mut exact, full.as_bytes()),
        Ok(vec![format!("head 200 [\"x-long: {}\"]", "a".repeat(35))])
    );
    // A 2xx to CONNECT opens a tunnel: the bytes after its head are the bytes of the tunnel, whatever its fields say.
    let mut proxy = Connection::new(1 << 16);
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
    let mut cut = Connection::new(1 << 16);
    cut.request(&get(b"example.com", b"/"), None).unwrap();
    assert_eq!(
        events(&mut cut, ok("content-length: 5\r\n", "hel").as_bytes()).map(|events| events.len()),
        Ok(2)
    );
    assert_eq!(
        rule(cut.closed(&mut |_| {})),
        Err("the connection closed inside a response")
    );
}
