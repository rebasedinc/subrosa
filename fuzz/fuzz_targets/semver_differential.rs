//! Differential SemVer fuzzing against Cargo's implementation, the `semver`
//! crate. The input splits at the first newline into a version and a
//! requirement. Both implementations must agree on what parses, how it
//! displays, how versions order, and which versions a requirement matches.
//! Compatibility buckets must agree with the caret matching of `semver`.

#![no_main]

use subrosa::format::semver::{Version, VersionReq};

fn run(data: &[u8]) {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let (left, right) = text.split_once('\n').unwrap_or((text, text));

    let ours = Version::parse(left);
    let theirs = left.parse::<semver::Version>();
    assert_eq!(
        ours.is_ok(),
        theirs.is_ok(),
        "version {left:?}: ours {ours:?}, semver {theirs:?}"
    );
    let ours_right = Version::parse(right);
    let theirs_right = right.parse::<semver::Version>();
    assert_eq!(ours_right.is_ok(), theirs_right.is_ok(), "version {right:?}");

    if let (Ok(a), Ok(b), Ok(sa), Ok(sb)) = (&ours, &ours_right, &theirs, &theirs_right) {
        assert_eq!(a.to_string(), sa.to_string());
        assert_eq!(a.cmp(b), sa.cmp(sb), "{left:?} vs {right:?}");
    }

    let req = VersionReq::parse(right);
    let their_req = right.parse::<semver::VersionReq>();
    assert_eq!(
        req.is_ok(),
        their_req.is_ok(),
        "requirement {right:?}: ours {req:?}, semver {their_req:?}"
    );
    if let (Ok(req), Ok(their_req)) = (&req, &their_req) {
        assert_eq!(req.to_string(), their_req.to_string(), "requirement {right:?}");
        if let (Ok(version), Ok(their_version)) = (&ours, &theirs) {
            assert_eq!(
                req.matches(version),
                their_req.matches(their_version),
                "{right:?} matching {left:?}"
            );
        }
    }

    // Two releases a <= b share a compatibility bucket exactly when `^a`
    // matches b, the rule Cargo unifies versions by. Prereleases are out of
    // scope: one shares its release's bucket, but by design a caret
    // requirement on another version never matches it.
    if let (Ok(a), Ok(b), Ok(their_b)) = (&ours, &ours_right, &theirs_right)
        && a.pre.is_empty()
        && b.pre.is_empty()
        && a <= b
    {
        let caret = format!("^{}.{}.{}", a.major, a.minor, a.patch);
        let their_caret = caret
            .parse::<semver::VersionReq>()
            .expect("a caret requirement on a release parses");
        assert_eq!(
            a.compat_bucket() == b.compat_bucket(),
            their_caret.matches(their_b),
            "buckets of {left:?} and {right:?} disagree with `{caret}`"
        );
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
