# HPACK fixtures

- `rfc7541-huffman.txt`: each row of the Huffman code of RFC 7541, Appendix B, as the RFC text writes it: the
  symbol, the code as bits, the code as hex, and its length.
- `hpack-test-case/`: from github.com/http2jp/hpack-test-case at `8a1406e7d14bfcb6c046021f13cc15cfb162726d` (MIT,
  see `LICENSE`). For four encoders, `story_15.json` (requests) and `story_24.json` (responses): the header block of
  each case in hex (`wire`), its fields (`headers`), and the `SETTINGS_HEADER_TABLE_SIZE` before it
  (`header_table_size`). `nghttp2-change-table-size` changes the size of its table.

`src/sys/net/hpack/tests.rs` reads them.
