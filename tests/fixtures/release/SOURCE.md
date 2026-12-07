# Release fixtures

`make.py` writes each archive and its `.sha256` file. Two runs give the same bytes.

Each archive holds the release of one host: the entry `RELEASE` and the program.
`RELEASE` states version 0.1.0 and the all-zero test revision on one line.
The program has mode 0755 and the seven bytes `new sr\n`.
Each gzip archive is a USTAR archive that Python's `tarfile` and `gzip` wrote with timestamps of zero.
The Windows archive is a zip with deflated entries that Python's `zipfile` wrote with the time 2026-01-01 00:00.
The SHA-256 files use the two-space output format of `sha256sum`.
OpenSSH signed each checksum with the private release identity and SHA-256.
The namespace is `loadingalias/subrosa:cargo-xtask-dist-build`.
OpenSSH signed each `.other` receipt with a separate temporary Ed25519 key and the same namespace.
