use super::{registry, unpacks};

/// Contract: a package never fails its own unpack. So the entries of an archive declare at
/// most the bytes that the unpack of each consumer takes, 512 MiB or 20 times the archive when that is more, and each
/// other archive is SR4012 at package time. Catches a bound of its own beside that of the unpack, such as 512 MiB
/// alone, and a bound one byte off. Oracle: the `MAX_UNPACK_SIZE` (512 MiB) and the `MAX_COMPRESSION_RATIO` (20) of
/// Cargo, by hand.
#[test]
fn a_package_holds_no_more_than_its_unpack_takes() {
    let mib = 1 << 20;
    let code = |declared: u64, length: u64| unpacks("app", declared, length).map_err(|error| error.code);
    assert_eq!(code(512 * mib, 1), Ok(()));
    assert_eq!(code(512 * mib + 1, 1), Err("SR4012"));
    assert_eq!(code(2000 * mib, 100 * mib), Ok(()));
    assert_eq!(code(2000 * mib + 1, 100 * mib), Err("SR4012"));
}

/// Contract: a package takes the registry that the command names when its `publish` names it,
/// else the one registry of its `publish`. A `publish` that does not name the registry of the command, an empty one,
/// and one of two registries with none named are SR4010. Catches a named registry that the `publish` does not hold, and
/// a choice of the first of two registries. Oracle: the rules of the designs, by hand.
#[test]
fn a_package_takes_the_registry_that_its_publish_names() {
    let publish = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
    let take = |names: &[&str], named| registry("app", Some(&publish(names)), named).map_err(|error| error.code);
    assert_eq!(registry("app", None, None).unwrap(), "crates-io");
    assert_eq!(registry("app", None, Some("corp")).unwrap(), "corp");
    assert_eq!(take(&["corp"], None), Ok("corp".to_owned()));
    assert_eq!(take(&["crates-io", "corp"], Some("corp")), Ok("corp".to_owned()));
    assert_eq!(take(&["crates-io", "corp"], None), Err("SR4010"));
    assert_eq!(take(&["crates-io"], Some("corp")), Err("SR4010"));
    assert_eq!(take(&[], Some("corp")), Err("SR4010"));
    assert_eq!(take(&[], None), Err("SR4010"));
}
