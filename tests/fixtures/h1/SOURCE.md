# HTTP/1.1 fixtures

Each byte that a server sent to the HTTP/1.1 engine of subrosa over TCP on 2026-10-22, for two GET requests on one
connection, each with `host` and `user-agent: sr`, the second after the first response ended. The SHA-256 of each body
comes from `curl --http1.1` (`--http2-prior-knowledge` for nghttp2.org, whose bodies are the same):

| File | Server | Paths | Framing | SHA-256 of each body |
| --- | --- | --- | --- | --- |
| `nghttp2-org.bin` | nghttpx | `/`, `/stylesheets/screen.css` | `content-length` | `347857cd908d19b1bcd03b67253b738f0ce9f3423af39e380527e6428aaf5ba7`, `80d4404b834c034238ac2e3caeb3a6f24dd093432fd13c5f0e64da9b0d9334bb` |
| `example-com.bin` | example.com | `/`, `/` | chunked | `25ddf2c883e0d1958ea971d279a7e4f0fd446724ee3db7db19dadabd4a62e484` (577 bytes), twice |

`src/sys/net/h1/tests.rs` replays them.
