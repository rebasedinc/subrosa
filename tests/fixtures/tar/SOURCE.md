# Tar fixtures

- `cfg-if-1.0.4.tar`: the archive of cfg-if 1.0.4 from crates.io (`gunzip` of its `.crate`), as Cargo writes it in
  the GNU format. The SHA-256 of each file comes from `tar -xf` of bsdtar 3.5.3. Cargo writes the files that it makes
  (`.cargo_vcs_info.json`, `Cargo.lock`, and `Cargo.toml`) with the time 1, and with no user, group, or device
  numbers. Each other file has the form of `format::tar::Writer`. Of the 3,920 archives of a Cargo cache
  (2026-10-29), 3,450 have this form, 67 of them with GNU `L` entries. Earlier Cargo wrote 216 with the time
  123456789, 54 with the time 0, and 200 with the users, the modes, and the times of the host.
- `pax.tar`, `gnu.tar`, and `ustar.tar`: written by bsdtar 3.5.3 (`tar --format pax|gnutar|ustar -cf`, with
  `COPYFILE_DISABLE=1`). `pax.tar` and `gnu.tar` hold a directory `d/` with a file, a hard link to it, a symbolic
  link, and a file at a path of 133 bytes, which takes a pax `path` record or a GNU `L` entry. `ustar.tar` holds a
  file at a path of 124 bytes, which takes the prefix field. The entries come from `tar -tvf`. The archives use the fixture owner and group, numeric IDs of zero, and no host extended attributes.
- `sr.tar`: written by `format::tar::Writer` on 2026-10-29 (`SUBROSA_BLESS=1 cargo test --locked --lib format::tar`). It
  holds five files at paths of 99, 100, 101, 255, and 300 bytes. The last three take a GNU `L` entry. GNU tar 1.35
  lists them (`TZ=UTC gtar -tvvf sr.tar --numeric-owner --full-time`), here with each run of one letter as a count:

  ```text
  -rw-r--r-- 0/0               0 2006-07-24 01:21:28 p-0.1.0/src/{84 a}.rs
  -rwxr-xr-x 0/0             513 2006-07-24 01:21:28 p-0.1.0/src/{85 b}.rs
  -rw-r--r-- 0/0               1 2006-07-24 01:21:28 p-0.1.0/src/{86 c}.rs
  -rw-r--r-- 0/0             512 2006-07-24 01:21:28 p-0.1.0/src/d/{238 d}.rs
  -rwxr-xr-x 0/0              13 2006-07-24 01:21:28 p-0.1.0/tests/{140 e}/{142 f}.rs
  ```

  `gtar -xf` extracts the bodies with these first 16 digits of their SHA-256: `e3b0c44298fc1c14`,
  `0ddc2807b9a31ee4`, `2e7d2c03a9507ae2`, `640440dcc02502c8`, and `536e506bb90914c2`. `tar -tvf` of bsdtar 3.5.3 lists
  the same modes, sizes, and paths. The writer gives the `L` entry and the header of the path of 124 bytes in
  `android-activity-0.6.1.crate` the bytes that Cargo wrote there (checked on 2026-10-29).

`src/format/tar/tests.rs` reads them.
