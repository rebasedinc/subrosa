# COFF object names

`app-left.coff` and `app-right.coff` come from two cold native MSVC debug builds.
The pinned compiler is nightly-2026-10-15, revision `7df81381d`.
Both objects contain the same code and a different seven-byte invocation suffix in `S_OBJNAME`.
`origin.json` records the exact archive members, hashes, and record offsets.

`app-stable.coff` replaces that suffix at offset 725 with `0000000`.
Its section auxiliary checksum at offset 1723 follows LLVM's zero-initialized JamCRC rule.
Python `zlib.crc32(section, 0xffffffff) ^ 0xffffffff` supplies the independent checksum.
No other byte changes.

`bigobj.coff` is a literal fixture from LLVM's COFF and CodeView layouts.
It has a 56-byte header, one 40-byte section header, one symbol, one auxiliary symbol, and a four-byte string table.
Its debug section has one `S_OBJNAME` record for `x.123abcd.rcgu.o`.
`bigobj-stable.coff` changes only the suffix and the checksum.

The evidence root retains `coff-fixtures-20261101.py`, which generates these fixtures without the production codec.
The normal-object pair remains in the checksum-verified Windows archive.
The fuzz corpus retains the first object and the bigobj fixture.

Sources: [LLVM COFF layouts](https://github.com/llvm/llvm-project/blob/main/llvm/include/llvm/BinaryFormat/COFF.h),
[LLVM COFF writer](https://github.com/llvm/llvm-project/blob/main/llvm/lib/MC/WinCOFFObjectWriter.cpp).

The `archive-*.rlib` conformance containers combine retained compiler fragments with literal COFF archive headers.
Their symbol indexes contain no exported names. Their regular metadata holds fixed opaque bytes.
The selected Rust object and `lib.rmeta-link` wrapper come from the retained pairs.
A native member retains its original debug name. The normalizer must leave that whole member unchanged.
The expected archive changes only Rust member names, their debug records, checksums, and link-metadata references.
`archive-origin.json` records component origins and complete hashes.
The evidence root retains `archive-fixtures-20261101.py`, which assembles and transforms these containers independently.
The archive fuzz seed is the valid 2,908-byte prefix through the selected Rust object.

The `rustc-*.rlib` files are literal compiler archives from Windows. Each is a cold compile of
`pub fn one() -> u8 { 1 }` with `--crate-type lib --crate-name plain --edition 2021 -C debuginfo=2 -C incremental=<dir>`.
`rustc-1.98-left.rlib` and `rustc-1.98-right.rlib` come from rustc 1.98.1, at one output path.
They differ only in the invocation suffix at offsets 310, 2436, and 5965, and in the debug checksum at offset 6805.
Their link metadata ends after the object names. rustc 1.99 adds a second list.
`rustc-1.78.rlib` comes from rustc 1.78.0. rustc writes no `lib.rmeta-link` member before 1.97.
SHA-256: `b4b66aa5fb8b3a723b0f15323af0d795389ec84e624b37f25cc352689eef0aae` (1.98 left),
`faa8818e299c56cd9baa600d1935c649c73ba3eb394d67d03b7286f921de536e` (1.98 right),
`69c6a6b6a36fc62758bb164b4d5cdd83c3c52358df02e3cd5b63c4575b882cc9` (1.78).
