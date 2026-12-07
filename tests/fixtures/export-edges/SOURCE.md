# Export edge registry

`make.py` writes each crate archive and its line of the index (`python3 -I make.py .`).
Python's `tarfile` and `gzip` write each archive with timestamps of zero, so two runs give equal bytes.

- `user` 1.0.0 takes `base` ^1, and `extra` ^1 and `spare` ^1 when its features `with-extra` and `with-spare` turn
  them on. A root `[patch]` gives each one as a member of the test workspace.
- `multi` 0.52.0, 0.59.0, 0.61.2, and 0.101.0 are four compatibility lines, as `windows-sys` has in sqlx, and
  `hold52`, `hold59`, `hold61`, and `hold101` each take one.
- `wide` 1.0.0 takes `posix` on Unix, then `multi` `>=0.60` on Windows with the feature `f` and no default features,
  as `termina` 0.3.3 takes `rustix` and `windows-sys`. `bridge` 1.0.0 takes `wide`.
- `host` 1.0.0 names `bridge` only in its weak feature `default = ["bridge?/x"]`, so only the lock rule of Cargo needs
  `bridge` and `wide`.
