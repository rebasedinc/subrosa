//! JSONTestSuite conformance (vendored in `tests/fixtures/json/JSONTestSuite`,
//! from github.com/nst/JSONTestSuite at 1ef36fa, MIT).

use std::{fs, path::Path};

use subrosa::format::json::Reader;

/// Implementation-defined cases we accept. Every other `i_` case is rejected:
/// lone or inverted surrogates, invalid or non-UTF-8 input, a byte order
/// mark, and nesting deeper than the default limit.
const ACCEPTED_I: &[&str] = &[
    // The grammar alone decides which numbers are accepted, and they are kept
    // as text. Whether a value fits is decided only when a decoder converts it.
    "i_number_double_huge_neg_exp.json",
    "i_number_huge_exp.json",
    "i_number_neg_int_huge_exp.json",
    "i_number_pos_double_huge_exp.json",
    "i_number_real_neg_overflow.json",
    "i_number_real_pos_overflow.json",
    "i_number_real_underflow.json",
    "i_number_too_big_neg_int.json",
    "i_number_too_big_pos_int.json",
    "i_number_very_big_negative_int.json",
];

fn parses(input: &[u8]) -> bool {
    let Ok(mut reader) = Reader::new(input) else {
        return false;
    };
    loop {
        match reader.next_event() {
            Ok(Some(_)) => {}
            Ok(None) => return true,
            Err(_) => return false,
        }
    }
}

/// Contract: the reader accepts every `y_` case and rejects every `n_` case of
/// JSONTestSuite. Each `i_` case matches the decision in `ACCEPTED_I`. Oracle:
/// the vendored suite. Catches a grammar error and an incomplete vendored copy.
#[test]
fn json_test_suite() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/json/JSONTestSuite");
    let mut failures = Vec::new();
    let mut counts = [0usize; 3];
    for entry in fs::read_dir(&dir).expect("the vendored suite exists") {
        let path = entry.expect("readable directory").path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        let expected = match name.get(..2) {
            Some("y_") => true,
            Some("n_") => false,
            Some("i_") => ACCEPTED_I.contains(&name.as_str()),
            _ => continue,
        };
        counts[usize::from(name.starts_with("n_")) + 2 * usize::from(name.starts_with("i_"))] += 1;
        let input = fs::read(&path).expect("readable fixture");
        if parses(&input) != expected {
            failures.push(format!(
                "{name}: expected {}",
                if expected { "accept" } else { "reject" }
            ));
        }
    }
    failures.sort();
    assert_eq!(counts, [95, 188, 35], "the vendored suite is complete (y, n, i)");
    assert!(
        failures.is_empty(),
        "{} cases disagree:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
