//! Test selector fuzz target, with a pattern matcher by dynamic programming as the oracle. The first byte 0xFF separates
//! the words of a selector from the name of a test. UTF-8 never contains this byte. Parsing never panics, an accepted
//! selector parses back to itself from its text, and a selector that takes a test can take its crate. A `test:` term
//! with the first word as its pattern takes the name exactly when the oracle does.

#![no_main]

use subrosa::project::Selector;

fn run(data: &[u8]) {
    let (text, name) = data.split_at(data.iter().position(|&byte| byte == 0xff).unwrap_or(data.len()));
    let (Ok(text), Ok(name)) = (
        std::str::from_utf8(text),
        std::str::from_utf8(name.get(1..).unwrap_or_default()),
    ) else {
        return;
    };
    let krate = ("package", "crate", "test");
    if let Ok(selector) = Selector::parse(text) {
        assert_eq!(Selector::parse(&selector.text).as_ref(), Ok(&selector), "{text:?}");
        // The plan keeps a crate when the selector can take a test of it, so it never drops a test that it takes.
        assert!(
            !selector.takes(&[(krate, Some(name))]) || selector.takes(&[(krate, None)]),
            "{text:?} takes {name:?}, not its crate"
        );
    }
    // A pattern that starts with `:` makes `test::…` a word, not a term.
    let Some(pattern) = text
        .split_whitespace()
        .next()
        .filter(|pattern| !pattern.starts_with(':'))
    else {
        return;
    };
    let selector = Selector::parse(&format!("test:{pattern}")).expect("each pattern makes a term");
    assert_eq!(
        selector.takes(&[(krate, Some(name))]),
        matches(pattern.as_bytes(), name.as_bytes()),
        "{pattern:?} {name:?}"
    );
}

/// Whether `pattern` takes the whole of `name`, where `*` stands for any bytes: `taken[j]` says whether the pattern so
/// far takes the first `j` bytes of the name.
fn matches(pattern: &[u8], name: &[u8]) -> bool {
    let mut taken = vec![false; name.len() + 1];
    taken[0] = true;
    for &byte in pattern {
        let mut next = vec![false; name.len() + 1];
        let mut any = false;
        for at in 0..=name.len() {
            next[at] = match byte {
                b'*' => {
                    any |= taken[at];
                    any
                }
                _ => at > 0 && taken[at - 1] && name[at - 1] == byte,
            };
        }
        taken = next;
    }
    taken[name.len()]
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
