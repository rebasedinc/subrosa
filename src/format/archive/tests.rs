//! Conformance of the stable object names of incremental Rust archives.

use std::io::Cursor;

const INVALID: &str = "the owned Rust archive has invalid link records";

/// Gives the archive `bytes` stable names in memory, through the entry point that takes the file of a job.
fn stabilize(bytes: &mut [u8]) -> Result<(), String> {
    super::stabilize(&mut Cursor::new(bytes)).map_err(|error| error.to_string())
}

/// Contract: archive names and link-metadata references change with Rust object debug names.
/// Native members, regular metadata, indexes, code, and offsets stay byte-exact.
/// Catches an unchanged reference, a changed native member, and an unchecked archive bound.
/// Oracle: retained compiler fragments in a hand-assembled COFF archive and an independent Python transform.
#[test]
fn rust_archives_keep_member_names_and_link_references_together() {
    let expected = include_bytes!("../../../tests/fixtures/coff/archive-stable.rlib");
    for source in [
        include_bytes!("../../../tests/fixtures/coff/archive-left.rlib").as_slice(),
        include_bytes!("../../../tests/fixtures/coff/archive-right.rlib").as_slice(),
    ] {
        let mut bytes = source.to_vec();
        assert_eq!(stabilize(&mut bytes), Ok(()));
        assert_eq!(bytes, expected.as_slice());
        // A prefix that ends before the link metadata is an archive with no Rust object to select, so it stays as is.
        // The Rust object ends at 2908. The final native member is optional for this prefix.
        for end in 0..source.len() {
            let mut prefix = source[..end].to_vec();
            let result = stabilize(&mut prefix);
            if [8, 72, 144, 268, 348].contains(&end) {
                assert_eq!((result, prefix.as_slice()), (Ok(()), &source[..end]));
            } else if end == 2908 {
                assert_eq!(result, Ok(()));
                assert_eq!(prefix, expected[..end]);
            } else {
                assert_eq!(result, Err(INVALID.to_owned()), "truncated at {end}");
            }
        }
        let mut missing = source.to_vec();
        missing[582..598].copy_from_slice(b"/9999999999     ");
        assert_eq!(stabilize(&mut missing), Err(INVALID.to_owned()));
        let mut marker = source.to_vec();
        marker[533] = 0;
        assert_eq!(stabilize(&mut marker), Err(INVALID.to_owned()));
    }
}

/// Contract: the archive normalization accepts the Rust archive of each toolchain that subrosa supports. rustc 1.97 and
/// 1.98 end the link metadata after the object names, and rustc 1.99 adds a list of native library names. rustc 1.78
/// writes no invocation suffix, so its archive stays as rustc wrote it. Catches a decoder that needs the second list,
/// and an archive with no link metadata that fails. Oracle: two cold compiles of one library by rustc 1.98.1, which
/// differ only in their invocation suffixes, and one by rustc 1.78.0.
#[test]
fn each_supported_rustc_writes_an_archive_that_sr_accepts() {
    let left = include_bytes!("../../../tests/fixtures/coff/rustc-1.98-left.rlib");
    let right = include_bytes!("../../../tests/fixtures/coff/rustc-1.98-right.rlib");
    let stable = |source: &[u8]| {
        let mut bytes = source.to_vec();
        assert_eq!(stabilize(&mut bytes), Ok(()));
        bytes
    };
    let (stable_left, stable_right) = (stable(left), stable(right));
    // The compiles differ only in the suffix of the member name, the link metadata, and the debug name, and in the
    // checksum of the debug section at 6805.
    let suffixes = [310, 2436, 5965].map(|at| at..at + 7);
    for (at, (before, after)) in left.iter().zip(&stable_left).enumerate() {
        let changes = suffixes.iter().any(|suffix| suffix.contains(&at)) || (6805..6809).contains(&at);
        assert!(changes || before == after, "byte {at} changed");
    }
    for suffix in suffixes {
        assert_eq!(
            (&left[suffix.clone()], &stable_left[suffix]),
            (b"1ip9waq".as_slice(), b"0000000".as_slice())
        );
    }
    assert_eq!(stable_left, stable_right);
    let old = include_bytes!("../../../tests/fixtures/coff/rustc-1.78.rlib");
    assert_eq!(stable(old), old);
}

/// Contract: each compile of an incremental library gives one archive on each object format: GNU with ELF link
/// metadata, and BSD with Mach-O link metadata. Only the seven-byte invocation suffix of the member name and of its
/// link-metadata reference becomes `0000000`. rustc 1.88 to 1.96 write no link metadata, so the name alone selects the
/// Rust object. An archive of rustc 1.78 stays as rustc wrote it. Catches a GNU long name that ends with `/\n`, a BSD
/// name before its data, a missed ELF or Mach-O section, an archive of rustc 1.88 that keeps its random name, and a
/// byte that changes outside the suffixes. Oracle: two cold incremental compiles of one library by the pinned rustc on
/// Linux and on macOS, and by rustc 1.88.0 on macOS, which differ only at these offsets (`tests/fixtures/archive/`).
#[test]
fn each_object_format_gives_one_archive_for_each_compile() {
    let stable = |source: &[u8]| {
        let mut bytes = source.to_vec();
        assert_eq!(stabilize(&mut bytes), Ok(()));
        bytes
    };
    let pairs: [(&[u8], &[u8], &[usize]); 3] = [
        (
            include_bytes!("../../../tests/fixtures/archive/elf-left.rlib"),
            include_bytes!("../../../tests/fixtures/archive/elf-right.rlib"),
            &[231, 3281],
        ),
        (
            include_bytes!("../../../tests/fixtures/archive/macho-left.rlib"),
            include_bytes!("../../../tests/fixtures/archive/macho-right.rlib"),
            &[3233, 3363],
        ),
        (
            include_bytes!("../../../tests/fixtures/archive/macho-1.88-left.rlib"),
            include_bytes!("../../../tests/fixtures/archive/macho-1.88-right.rlib"),
            &[2811],
        ),
    ];
    for (left, right, suffixes) in pairs {
        let stable_left = stable(left);
        assert_eq!(stable_left, stable(right));
        let suffixes: Vec<_> = suffixes.iter().map(|&at| at..at + 7).collect();
        for (at, (before, after)) in left.iter().zip(&stable_left).enumerate() {
            match suffixes.iter().any(|suffix| suffix.contains(&at)) {
                true => assert_eq!(*after, b'0', "byte {at}"),
                false => assert_eq!(before, after, "byte {at} changed"),
            }
        }
    }
    let old = include_bytes!("../../../tests/fixtures/archive/elf-1.78.rlib");
    assert_eq!(stable(old), old);
}
