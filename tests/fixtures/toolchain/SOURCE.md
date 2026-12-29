# Toolchain fixtures

`make.py` wrote each file on 2026-10-23 with the `tarfile` and the zlib of Python 3 and xz-utils 5.8.4
(`python3 -I make.py .`), the archives of `rustc` again on 2026-10-27, those of `rust-src` on 2026-10-28, and
`custom.tar.gz` and `nested.tar.gz` on 2026-12-27. Python 3 compressed the same tar as `nested.tar.bz2` on 2026-12-29.
The other archives hold four components in the
layout of the Rust dist. Each holds its top directory `<package>-1.99.1-<target>/`, the directory of its component
with its files and its `manifest.in`, and the files at the top that rustup reads (`install.sh`, `components`).

- `rustc.tar.gz`, `rustc.tar.xz`: `bin/rustc` (a script that prints the `rustc -vV` of 1.99.1, and each target's cfg facts, crate name, and split debug layouts), a `lib/libLLVM*`, a `lib/librustc_driver*`, a `gcc-ld/ld.lld`, and a license.
- `rust-std-a.tar.gz`, `rust-std-a.tar.xz`: a standard library of the target `a`, and the same license at the same path.
- `rust-std-b.tar.gz`, `rust-std-b.tar.xz`: a standard library of the target `b`.
- `rust-src.tar.gz`, `rust-src.tar.xz`: the roots of `core` and `std` below `lib/rustlib/src/rust/library`, the
  component of the target `*`.
- `broken.tar.gz`: the tar of `rust-std-a` with one bit of the checksum of its second file header changed.
- `custom.tar.gz`: a custom toolchain, with its sysroot at the top, as `tar -C <sysroot> -czf <file> .` writes it. It holds
  the files of `rustc`, its name on Windows `bin/rustc.exe`, the standard library of `a`, and a hard link of the
  `lib/libLLVM*`.
- `nested.tar.gz`, `nested.tar.bz2`: the same sysroot in `rust/`, beside `llvm/bin/clang`, as the archive of Solana holds its own.

Each `.tar.gz` is zlib at level 6, and each `.tar.xz` is `xz -c -T1 -6 -C none`, as the dist writes it. `cases.txt`
holds each file that a sysroot takes from an archive: the archive, `x` for an executable or `f`, the SHA-256 of its
bytes, and its path in the sysroot.
