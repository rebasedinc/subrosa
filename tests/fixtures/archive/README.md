# Incremental Rust archives

Each archive is the `libutil.rlib` of one cold incremental compile (`-C incremental`, `-C debuginfo=2`, edition 2021)
of a library with two public functions. `elf-left.rlib` and `elf-right.rlib` come from the pinned compiler,
nightly-2026-10-15 (revision `7df81381d`), on Linux AArch64: GNU archives with ELF objects. `macho-left.rlib` and
`macho-right.rlib` come from the same compiler on macOS AArch64: BSD archives with Mach-O objects. `elf-1.78.rlib`
comes from rustc 1.78.0 on Linux AArch64, which writes no `lib.rmeta-link` member and no invocation suffix.
`macho-1.88-left.rlib` and `macho-1.88-right.rlib` come from rustc 1.88.0 on macOS AArch64, at one output path and
one incremental path. rustc 1.88 writes the invocation suffix but no `lib.rmeta-link` member.

The two archives of each pair differ only in the seven-byte invocation suffix of the name of their one Rust object:
in the member name and in the link-metadata reference. A text search for `util.<cgu>.<suffix>.rcgu.o` gives the
offsets, 231 and 3281 in each ELF archive, 3233 and 3363 in each Mach-O archive, and 2811 in each rustc 1.88
archive. A byte comparison of each pair gives no other difference.

`split-left.dwo` and `split-right.dwo` are the split debug files of one library, which nightly-2026-12-05 (revision
`61893d563`) compiled for x86-64 Linux in two cold sessions (`-C incremental`, `-C debuginfo=2`,
`-C split-debuginfo=unpacked`, edition 2024). Each session had its own output directory, with
`--remap-path-prefix=<directory>=/split/unit-a` and `/split/unit-b`. `cmp -l` gives three differences: the letter of
the directory (219), the invocation suffix (253 to 259), and the ID of the unit (315 to 322).

SHA-256: `622862d969aeb741355a1499ca9f353e02dd49572d994973812a4716428abdd0` (1.88 left),
`c0ea080e1ce7e65e518963a50f13fc828b9347a3c1d92250b51d1e7b633fac83` (1.88 right).
