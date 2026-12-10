//! Displayed versions and requirements must parse again. A requirement must still match the same probe versions.
//! Parse errors must point inside the input on UTF-8 character boundaries.

#![no_main]

use std::cmp::Ordering;

use subrosa::format::semver::{Version, VersionReq};

fn run(data: &[u8]) {
    let Ok(text) = std::str::from_utf8(data) else { return };
    match Version::parse(text) {
        Ok(version) => {
            let shown = version.to_string();
            assert_eq!(
                Version::parse(&shown).as_ref(),
                Ok(&version),
                "{text:?} displays as {shown:?}"
            );
            assert_eq!(version.cmp(&version), Ordering::Equal);
            let _ = version.compat_bucket();
        }
        Err(error) => assert!(
            text.get(error.span()).is_some(),
            "{error:?} is outside {text:?} or splits a character"
        ),
    }
    match VersionReq::parse(text) {
        Ok(req) => {
            let shown = req.to_string();
            let reparsed = VersionReq::parse(&shown).unwrap_or_else(|error| panic!("{shown:?}: {error}"));
            assert_eq!(reparsed.to_string(), shown, "display is not stable for {text:?}");
            for comparator in req.comparators() {
                let version = Version::new(
                    comparator.major(),
                    comparator.minor().unwrap_or(0),
                    comparator.patch().unwrap_or(0),
                );
                assert_eq!(req.matches(&version), reparsed.matches(&version));
            }
        }
        Err(error) => assert!(
            text.get(error.span()).is_some(),
            "{error:?} is outside {text:?} or splits a character"
        ),
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
