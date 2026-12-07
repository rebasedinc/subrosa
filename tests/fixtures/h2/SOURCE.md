# HTTP/2 fixtures

`nghttp2-org.bin`: each read of the bytes that nghttp2.org (nghttpx) sent to the HTTP/2 engine of subrosa over TCP with prior
knowledge, on 2026-10-22. subrosa sent its preface with a stream window of 16,384 bytes and a connection window of 65,535
bytes, then three GET requests on one connection, with `:scheme: http`, `:authority: nghttp2.org`, and
`user-agent: sr`, and each WINDOW_UPDATE as its consumer took the bytes of a read. Each of the 35 reads is its length in 4 bytes (big
endian), then its bytes. The SHA-256 of each body, from
`curl --http2-prior-knowledge`:

| Stream | Path | Length | SHA-256 |
| --- | --- | --- | --- |
| 1 | `/` | 6510 | `347857cd908d19b1bcd03b67253b738f0ce9f3423af39e380527e6428aaf5ba7` |
| 3 | `/stylesheets/screen.css` | 39082 | `80d4404b834c034238ac2e3caeb3a6f24dd093432fd13c5f0e64da9b0d9334bb` |
| 5 | `/documentation/` | 47099 | `1fdaffe914ed426ded759ebe01a14d99bf13fc475376d28dda73bc7b82244010` |

`src/sys/net/h2/tests.rs` replays it.
