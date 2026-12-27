//! Hand-written cases for what the differential fixtures
//! (`tests/semver_fixtures.rs`) cannot check: error kinds, offsets, and
//! messages, the comparator limit, and compatibility buckets.

use super::*;

fn v(text: &str) -> Version {
    Version::parse(text).unwrap_or_else(|error| panic!("{text:?}: {error}"))
}

fn req(text: &str) -> VersionReq {
    VersionReq::parse(text).unwrap_or_else(|error| panic!("{text:?}: {error}"))
}

/// Contract (`Error::span`, `Error::message`): the span is the whole character
/// at the offset, or an empty range at the end of the input. The message
/// describes the problem. Hand-derived: in `1.2.3-aé`, the `é` is bytes 7..9.
/// In `1.2.3-a_b`, the `_` is byte 7. `1.2` ends at 3. Catches a span cut
/// inside a character, and a span past the end of the input.
#[test]
fn errors_have_a_span_and_a_message() {
    let cases = [
        ("1.2.3-aé", 7..9, "unexpected 'é' in the prerelease"),
        ("1.2.3-a_b", 7..8, "unexpected '_' in the prerelease"),
        ("1.2", 3..3, "unexpected end in the minor version"),
    ];
    for (text, span, message) in cases {
        let error = Version::parse(text).unwrap_err();
        assert_eq!((error.span(), error.message()), (span, message.to_owned()), "{text:?}");
    }
}

/// Contract: each invalid version fails with its error kind at the byte where
/// the problem starts, as SemVer 2.0 and Cargo define validity. Expected kinds
/// and offsets are derived by hand. Catches an error reported at the wrong part
/// or offset, a leading zero accepted, and an overflow that wraps.
#[test]
fn versions_reject_with_offsets() {
    let cases: &[(&str, ErrorKind, usize)] = &[
        ("", ErrorKind::Empty, 0),
        ("1", ErrorKind::UnexpectedEnd(Part::Major), 1),
        ("1.2", ErrorKind::UnexpectedEnd(Part::Minor), 3),
        ("1.2.", ErrorKind::UnexpectedEnd(Part::Patch), 4),
        ("01.2.3", ErrorKind::LeadingZero(Part::Major), 1),
        ("1.2.3-01", ErrorKind::LeadingZero(Part::Pre), 6),
        ("1.2.3-", ErrorKind::EmptySegment(Part::Pre), 6),
        ("1.2.3-a..b", ErrorKind::EmptySegment(Part::Pre), 8),
        ("1.2.3+", ErrorKind::EmptySegment(Part::Build), 6),
        ("1.2.3 ", ErrorKind::UnexpectedChar(Part::Patch, ' '), 5),
        (" 1.2.3", ErrorKind::UnexpectedChar(Part::Major, ' '), 0),
        ("v1.2.3", ErrorKind::UnexpectedChar(Part::Major, 'v'), 0),
        ("1.2.3-a_b", ErrorKind::UnexpectedChar(Part::Pre, '_'), 7),
        ("18446744073709551616.0.0", ErrorKind::Overflow(Part::Major), 0),
    ];
    for &(text, kind, offset) in cases {
        let error = Version::parse(text).unwrap_err();
        assert_eq!((error.kind, error.offset), (kind, offset), "{text:?}");
    }
    // Build metadata can have leading zeros. Prerelease numbers cannot.
    v("1.2.3+01");
    v("1.2.3-0a");
}

/// Contract: the compatibility bucket is the leftmost nonzero part, as Cargo's caret rule defines it. A prerelease
/// does not change the bucket. A bucket is spelled `1`, `0.9`, or `0.0.3`, and only that spelling
/// parses. Catches `0.x` versions in major buckets, accepted `0` or `0.0` buckets, accepted leading zeros, and
/// spellings that fail to parse back.
#[test]
fn compat_buckets() {
    let cases = [
        ("1.9.3", Bucket::Major(1), "1"),
        ("0.4.7", Bucket::Minor(4), "0.4"),
        ("0.0.3", Bucket::Patch(3), "0.0.3"),
    ];
    for (version, bucket, spelling) in cases {
        assert_eq!(v(version).compat_bucket(), bucket);
        assert_eq!(
            (bucket.to_string(), Bucket::parse(spelling)),
            (spelling.to_owned(), Some(bucket))
        );
    }
    assert_eq!(v("2.0.0-rc.1").compat_bucket(), Bucket::Major(2));
    assert_eq!(Bucket::parse("0.0.0"), Some(Bucket::Patch(0)));
    for text in [
        "0",
        "0.0",
        "01",
        "0.07",
        "1.2",
        "1.0.0",
        "",
        ".1",
        "1.",
        "-1",
        "18446744073709551616",
    ] {
        assert_eq!(Bucket::parse(text), None, "{text:?}");
    }
}

/// Contract: a requirement whose lower bound is the version stays as its author wrote it, and one with a lower bound
/// below it rises. Catches `1` published as `1.0.0`, which reports a raised requirement for a set of versions that did
/// not change, and `>=1.0` with a second comparator of the same bound. Oracle: the versions of each requirement, by hand.
#[test]
fn a_requirement_rises_only_to_a_higher_lower_bound() {
    for (requirement, version, expected) in [
        ("1", "1.0.0", "1"),
        ("^0.3", "0.3.0", "^0.3"),
        ("~1", "1.0.0", "~1"),
        (">=1.0", "1.0.0", ">=1.0"),
        ("1.*", "1.0.0", "1.*"),
        ("1", "1.0.1", "1.0.1"),
        (">=1.0", "1.2.0", ">=1.0, >=1.2.0"),
        ("1.0.0-rc.1", "1.0.0", "1.0.0"),
    ] {
        assert_eq!(
            VersionReq::raise(requirement, &v(version)),
            expected,
            "{requirement} {version}"
        );
    }
}

/// Cargo export can raise a caret or tilde requirement at the largest version component without overflow.
#[test]
fn raising_a_requirement_preserves_its_upper_bound_at_u64_max() {
    for (requirement, version, expected) in [
        (
            "18446744073709551615",
            "18446744073709551615.2.1",
            "18446744073709551615.2.1",
        ),
        (
            "~1.18446744073709551615",
            "1.18446744073709551615.1",
            "~1.18446744073709551615.1",
        ),
        (
            "^0.0.18446744073709551615",
            "0.0.18446744073709551615",
            "^0.0.18446744073709551615",
        ),
        (
            "~18446744073709551615",
            "18446744073709551615.0.1",
            "~18446744073709551615, >=18446744073709551615.0.1",
        ),
    ] {
        assert_eq!(VersionReq::raise(requirement, &v(version)), expected);
    }
}

/// Contract: a requirement displays in Cargo's canonical form, each invalid
/// requirement fails with its error kind, and at most 32 comparators parse.
/// Expected values are derived by hand from the Cargo book. Catches whitespace
/// kept in the display, a wildcard combined with other comparators, and a
/// missing comparator limit.
#[test]
fn requirements_parse_display_and_reject() {
    for (text, display) in [
        ("1.2.3", "^1.2.3"),
        ("  >= 1.2 ,<2  ", ">=1.2, <2"),
        ("*", "*"),
        (" x ", "*"),
        ("1.*", "1.*"),
        ("1.x.X", "1.*"),
        (">=1.*", ">=1"),
        ("=1.2.3-rc.1+build", "=1.2.3-rc.1"),
        ("~0", "~0"),
    ] {
        assert_eq!(req(text).to_string(), display, "{text:?}");
    }
    let cases: &[(&str, ErrorKind)] = &[
        ("", ErrorKind::UnexpectedEnd(Part::Major)),
        ("1 2", ErrorKind::ExpectedComma('2')),
        ("1,", ErrorKind::UnexpectedEnd(Part::Major)),
        ("*, 1", ErrorKind::WildcardNotAlone),
        ("1, *", ErrorKind::WildcardNotAlone),
        ("*1", ErrorKind::UnexpectedAfterWildcard),
        ("1.*.3", ErrorKind::UnexpectedAfterWildcard),
        ("1.2-alpha", ErrorKind::ExpectedComma('-')),
        (">= 01", ErrorKind::LeadingZero(Part::Major)),
        ("\t1", ErrorKind::UnexpectedChar(Part::Major, '\t')),
    ];
    for &(text, kind) in cases {
        assert_eq!(
            VersionReq::parse(text).map_err(|error| error.kind),
            Err(kind),
            "{text:?}"
        );
    }
    let allowed = vec!["1"; 32].join(",");
    assert_eq!(req(&allowed).comparators().len(), 32);
    let excessive = vec!["1"; 33].join(",");
    assert_eq!(
        VersionReq::parse(&excessive).map_err(|error| error.kind),
        Err(ErrorKind::TooManyComparators)
    );
}
