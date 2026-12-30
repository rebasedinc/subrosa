use super::stabilize;
use crate::format::archive::invocation_suffix;

/// Contract (LLVM COFF): private objects keep code and symbols byte-exact.
/// Only `S_OBJNAME` invocation suffixes and their section checksums change.
/// Catches absolute alignment, incomplete symbol bounds, and a missed checksum.
/// Oracle: two retained compiler objects and a Python JamCRC transform, reviewed against LLVM's writer.
#[test]
fn private_objects_have_stable_debug_names_and_checksums() {
    let left = include_bytes!("../../../tests/fixtures/coff/app-left.coff");
    let right = include_bytes!("../../../tests/fixtures/coff/app-right.coff");
    let expected = include_bytes!("../../../tests/fixtures/coff/app-stable.coff");
    for source in [left.as_slice(), right.as_slice()] {
        let mut bytes = source.to_vec();
        assert_eq!(stabilize(&mut bytes), Ok(()));
        assert_eq!(bytes, expected.as_slice());
        for end in 0..source.len() {
            assert_eq!(
                stabilize(&mut source[..end].to_vec()),
                Err("the owned COFF object has invalid debug records"),
                "truncated at {end}"
            );
        }
    }
    let mut big = include_bytes!("../../../tests/fixtures/coff/bigobj.coff").to_vec();
    assert_eq!(stabilize(&mut big), Ok(()));
    assert_eq!(big, include_bytes!("../../../tests/fixtures/coff/bigobj-stable.coff"));
    for (name, expected) in [
        (b"app.unit.1rnb85q.rcgu.o".as_slice(), Some(9..16)),
        (b"app.unit.rcgu.o", None),
        (b"app.unit.12345678.rcgu.o", None),
        (b"app.unit.123_567.rcgu.o", None),
    ] {
        assert_eq!(invocation_suffix(name), expected);
    }
}

/// MSVC leaves the checksum of a private debug section at zero. Reject damage to a stored checksum or a shared section.
/// The COFF symbol table of app-left puts the checksums of sections 7 and 11 at 1723 and 1759. Only 11 is COMDAT.
#[cfg(windows)]
#[test]
fn only_a_private_compiler_section_can_omit_its_checksum() {
    let mut bytes = *include_bytes!("../../../tests/fixtures/coff/app-left.coff");
    bytes[1723..1727].fill(0);
    assert!(super::compiler_object(&bytes));
    assert_eq!(
        stabilize(&mut bytes),
        Err("the owned COFF object has invalid debug records")
    );
    bytes[1723] = 1;
    assert!(!super::compiler_object(&bytes));
    bytes[1723] = 0;
    bytes[1759..1763].fill(0);
    assert!(!super::compiler_object(&bytes));
}
