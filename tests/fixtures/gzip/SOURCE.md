# gzip fixtures

`make.py` wrote each file on 2026-10-22 with the zlib of Python 3. On 2026-10-29 it wrote each file again with the same
bytes, and added `literals-6.gz` and `sr-text.gz` (`python3 -I make.py . cfg-if-1.0.4.crate sr-text.gz`, zlib 1.2.12):

- `<input>-6.gz`: the default level, for a text of 37,623 bytes, 20,000 random bytes, 1 MiB of zeros, one byte, and no
  bytes. `bomb-6.gz` holds 16 MiB of zeros in 16,303 bytes.
- `literals-6.gz`: 16,000 bytes that hold no 3 bytes twice, so each byte is a literal. 13 values take the counts 1,
  2, 3, 5, and on (Fibonacci) to 377, and 64 other values share the rest. A Huffman code of these literals takes 17
  bits, so an encoder must cut it to 15.
- `text-0.gz` (stored blocks), `text-1.gz`, `text-9.gz`: the other levels.
- `text-huffman.gz`, `text-rle.gz`, `text-fixed.gz`: the strategies `Z_HUFFMAN_ONLY`, `Z_RLE`, and `Z_FIXED`.
- `text-fields.gz`: a header with each optional field (`FEXTRA`, `FNAME`, `FCOMMENT`, `FHCRC`).
- `codes.gz`: a member that `make.py` writes symbol by symbol, because zlib writes none of its parts. Its header has
  only `FEXTRA`, of 300 bytes. A fixed block gives `abc`, a copy of 3 bytes from distance 3, and 2,050 copies of 258
  bytes from distance 3, to 528,906 bytes. A last dynamic block gives `d`, a copy of 258 bytes from distance 3, and
  `e`. `d`, `e`, and the distance code 2 take codes of 12 bits. zlib inflates it to 529,166 bytes.
- `cfg-if-1.0.4.crate`: the archive that static.crates.io served (SHA-256
  `9330f8b2ff13f34540b44e946ef35111825727b38d33286ef986142615121801`). It inflates to `../tar/cfg-if-1.0.4.tar`.
- `sr-text.gz`: the member that `format::gzip::compress` gives for the text, 6,325 bytes, which
  `SUBROSA_BLESS=1 cargo test --locked --lib format::gzip` writes. `make.py` takes it as its third argument, and checks
  that zlib inflates it to the text, with no byte after the member.

`cases.txt` holds the length and the SHA-256 of the bytes that zlib inflates from each file but `bomb-6.gz`, which the
test of a sink that stops reads.

`tiny-0.1.0.crate` is the archive of the package `tiny 0.1.0`: `tiny-0.1.0/Cargo.toml` with
`[package]\nname = "tiny"\nversion = "0.1.0"\nedition = "2021"\n`, and an empty `tiny-0.1.0/src/lib.rs`. The
`tarfile` module of Python 3 wrote its ustar headers on 2026-10-27, with mode 0644 and time 0. `gzip.compress` with
time 0 wrote its member. Its SHA-256 is `8060b029cf72d5c25f6c9b156761f084ea26dc32f3472ae06dde84930765e68a`.

`process-wrap-9.1.0.crate` is the archive from `https://static.crates.io/crates/process-wrap/process-wrap-9.1.0.crate`.
Its license is `Apache-2.0 OR MIT`. Its SHA-256 is
`2e842efad9119158434d193c6682e2ebee4b44d6ad801d7b349623b3f57cdf55`.
C zlib 1.3 inflates it to 437,248 bytes, with SHA-256
`b6a7ef53913273644d60dd8ed22bf1abfae45d1eec3ef208425e0d601005a320`.
The ratio test covers its tar and PNG. Its original archive has 180,201 bytes.

The two `probe` archives contain a Cargo binary with its version set to the version in the filename.
Python's `tarfile` wrote each USTAR archive with zero timestamps. Python's `gzip` compressed it with a zero timestamp.
The binary prints `env!("CARGO_PKG_VERSION")` and the debug representation of its argument vector after the program name.
The project-tool test compares both values with literals.
