# Checksum log fixtures

`go/` holds records of `sum.golang.org`, the checksum database of Go, which writes the same formats (C2SP
`signed-note`, `tlog-checkpoint`, and `tlog-tiles` with RFC 6962 hashes). Fetched on 2026-10-22:

- `checkpoint`: `https://sum.golang.org/latest`, a tree of 69,819,052 records.
- `record-0` and `record-28818796`: the record text of `https://sum.golang.org/lookup/golang.org/x/text@v0.3.0` and
  `https://sum.golang.org/lookup/golang.org/x/mod@v0.20.0`, the lines after the record ID, before the blank line.
- `older`: the three lines of the checkpoint of the first lookup, a tree of 69,808,852 records.
- `tile/<L>/<N>[.p/<W>]`: each tile that the proofs of the test need, from `https://sum.golang.org/tile/8/<L>/<N>`.
  Go writes the height 8 in the path, and C2SP does not, so each file has the C2SP path.

The key of `sum.golang.org` comes from Go 1.27.3, `src/cmd/go/internal/modfetch/key.go`.

`base.cosigned` extends `base/checkpoint` with two Ed25519 cosignatures from Go's standard library.
The test seeds contain 32 bytes of 2 for `witness.example` and 32 bytes of 3 for `witness.two`.
Their Unix timestamps are 1700000000 and 1700000001. Both witnesses sign the same checkpoint text.
The key algorithm byte is 4. Each signature includes its eight-byte big-endian timestamp.
See the [C2SP cosignature specification](https://c2sp.org/tlog-cosignature@v1.1.0).

The signed notes of `src/format/log/tests.rs` come from Go's `golang.org/x/mod/sumdb/note`, vendored in Go 1.27.3
(`src/cmd/vendor/golang.org/x/mod/sumdb/note`). `note.GenerateKey` takes 32 bytes of 1 for `example.com/log` and 32
bytes of 2 for `witness.example`, and `note.Sign` signs the text with both keys.

`base/`, `fork/`, `fork6/`, and `repub/` are logs of the fixture registry (`tests/fixtures/registry`), which
`registry/` writes from the file `<log>.entries` of each, with the key of the seed of 32 bytes of 1. `witness/` is the
log of `base.entries` that the key of the seed of 32 bytes of 2 signs as `witness.example`:

```sh
cargo build --locked --manifest-path registry/Cargo.toml
for log in base fork fork6 repub; do
  rm -rf tests/fixtures/log/$log
  printf '%s\n' 0101010101010101010101010101010101010101010101010101010101010101 | \
    registry/target/debug/registry log tests/fixtures/log/$log example.com/log tests/fixtures/log/$log.entries
done
rm -rf tests/fixtures/log/witness
printf '%s\n' 0202020202020202020202020202020202020202020202020202020202020202 | \
  registry/target/debug/registry log tests/fixtures/log/witness witness.example tests/fixtures/log/base.entries
```

`fork.entries` gives another checksum to the first entry of `base.entries`, and adds `gamma 1.1.0`: another history
of the same log. `fork6.entries` is `fork.entries` without `gamma 1.1.0`: another history of the size of `base`.
`repub.entries` gives `beta 0.3.0` of `base.entries` the publisher `github fixture/moved
.github/workflows/publish.yml`: another history of the size of `base`, with the same checksums.
