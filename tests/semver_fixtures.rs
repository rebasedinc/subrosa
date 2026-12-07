//! SemVer differential fixtures: each version and requirement string in the
//! crates.io index, with what the `semver` crate of Cargo does with each.
//! `tools/semver-oracle` generates them. See `tests/fixtures/semver/SOURCE.md`.

use std::{borrow::Cow, collections::BTreeMap, fs, path::Path};

use subrosa::format::{
    json::{self, Event, Line},
    semver::{Version, VersionReq},
};

#[path = "../tools/semver-oracle/src/probes.rs"]
mod probes;
use probes::{checksum, probes};

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/semver")
        .join(name);
    fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// One fixture line: an array of strings and nulls.
fn fields(line: Line<'_>) -> Vec<Option<Cow<'_, str>>> {
    let invalid =
        |error: json::Error| -> ! { panic!("fixture byte {}: {}", line.offset + error.offset, error.message()) };
    let mut reader = line.reader().unwrap_or_else(|error| invalid(error));
    let mut out = Vec::new();
    while let Some(event) = reader.next_event().unwrap_or_else(|error| invalid(error)) {
        match event {
            Event::Str(text) => out.push(Some(text.decode())),
            Event::Null => out.push(None),
            _ => {}
        }
    }
    out
}

fn lines(bytes: &[u8]) -> impl Iterator<Item = Vec<Option<Cow<'_, str>>>> {
    json::lines(bytes).map(fields)
}

/// Contract: every version string in the crates.io index parses, displays, and
/// sorts as Cargo's `semver` crate does. Oracle: the output of
/// `tools/semver-oracle`, made with the pinned `semver`. Catches a parse,
/// display, or order that differs from Cargo, also an order that is not
/// antisymmetric.
#[test]
fn versions_parse_display_and_order_like_cargo() {
    let mut failures = Vec::new();
    let versions = fixture("versions.jsonl");
    let mut previous: Option<(Version, Cow<'_, str>)> = None;
    let mut count = 0;
    for fields in lines(&versions) {
        count += 1;
        let [Some(text), expected] = fields.as_slice() else {
            panic!("malformed line {fields:?}")
        };
        match (Version::parse(text), expected) {
            (Ok(version), Some(display)) => {
                if version.to_string() != *display {
                    failures.push(format!("{text:?}: displays as {version}, Cargo shows {display}"));
                }
                // The fixture lists accepted versions in Cargo's order. Each
                // sorts strictly after the one before, compared from both sides.
                if let Some((before, before_text)) = &previous
                    && (before >= &version || &version <= before)
                {
                    failures.push(format!("{before_text:?} should sort before {text:?}"));
                }
                previous = Some((version, text.clone()));
            }
            (Err(_), None) => {}
            (Ok(_), None) => failures.push(format!("{text:?}: accepted, Cargo rejects it")),
            (Err(error), Some(_)) => failures.push(format!("{text:?}: rejected ({error}), Cargo accepts it")),
        }
    }
    assert_eq!(count, 90_078, "version count from SOURCE.md");
    assert!(
        failures.is_empty(),
        "{} disagreements, first 20:\n{}",
        failures.len(),
        failures[..failures.len().min(20)].join("\n")
    );
}

/// Contract: every requirement string in the crates.io index parses, displays,
/// and matches the same probe versions as Cargo's `semver` crate. Oracle: the
/// output of `tools/semver-oracle`. Catches a requirement that matches a
/// different set of versions than Cargo.
#[test]
fn requirements_parse_display_and_match_like_cargo() {
    let mut failures = Vec::new();
    let mut count = 0;
    for fields in lines(&fixture("reqs.jsonl")) {
        count += 1;
        let [Some(text), display, sum] = fields.as_slice() else {
            panic!("malformed line {fields:?}")
        };
        match (VersionReq::parse(text), display, sum) {
            (Ok(req), Some(display), Some(sum)) => {
                if req.to_string() != *display {
                    failures.push(format!("{text:?}: displays as {req}, Cargo shows {display}"));
                    continue;
                }
                let comparators = req
                    .comparators()
                    .iter()
                    .map(|c| (c.major(), c.minor(), c.patch(), c.pre().as_str()));
                let mut versions = BTreeMap::new();
                let ours = checksum(probes(comparators).into_iter().map(|(a, b, c, pre)| {
                    let version = versions.entry(pre).or_insert_with(|| match pre {
                        "" => Version::new(0, 0, 0),
                        _ => Version::parse(&format!("0.0.0-{pre}")).expect("each probe has a valid prerelease"),
                    });
                    (version.major, version.minor, version.patch) = (a, b, c);
                    req.matches(version)
                }));
                if format!("{ours:016x}") != *sum {
                    failures.push(format!(
                        "{text:?}: matches a different set of probe versions than Cargo"
                    ));
                }
            }
            (Err(_), None, None) => {}
            (Ok(req), None, _) => failures.push(format!("{text:?}: accepted as {req}, Cargo rejects it")),
            (Err(error), Some(_), _) => failures.push(format!("{text:?}: rejected ({error}), Cargo accepts it")),
            _ => panic!("malformed line {fields:?}"),
        }
    }
    assert_eq!(count, 56_847, "requirement count from SOURCE.md");
    assert!(
        failures.is_empty(),
        "{} disagreements, first 20:\n{}",
        failures.len(),
        failures[..failures.len().min(20)].join("\n")
    );
}
