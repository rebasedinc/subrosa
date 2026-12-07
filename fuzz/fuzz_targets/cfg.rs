//! Platform condition fuzz target, with the platform parser of Cargo (`cargo-platform`) as the oracle. The first byte
//! 0xFF separates the condition from the context. UTF-8 never contains this byte. The context gives a target name,
//! then one cfg on each line. Parsing never panics, errors point inside the input, and an accepted condition displays
//! in a form that parses back to itself. subrosa and Cargo accept the same conditions, and agree on whether each holds in
//! the context.

#![no_main]

use std::str::FromStr;

use cargo_platform::{Cfg, Platform};
use subrosa::format::cfg::{Condition, ErrorKind};

fn run(data: &[u8]) {
    let (text, context) = data.split_at(data.iter().position(|&byte| byte == 0xff).unwrap_or(data.len()));
    let (Ok(text), Ok(context)) = (
        std::str::from_utf8(text),
        std::str::from_utf8(context.get(1..).unwrap_or_default()),
    ) else {
        return;
    };
    let ours = Condition::parse(text);
    match &ours {
        Ok(condition) => {
            let shown = condition.to_string();
            assert_eq!(
                Condition::parse(&shown).as_ref(),
                Ok(condition),
                "{text:?} displays as {shown:?}"
            );
        }
        // The parser of Cargo recurses with no limit, so a deeper predicate could exhaust the stack of the oracle.
        Err(error) if error.kind == ErrorKind::Depth => return,
        Err(error) => assert!(
            text.get(error.span()).is_some(),
            "{error:?} is outside {text:?} or splits a character"
        ),
    }
    let theirs = Platform::from_str(text);
    assert_eq!(
        ours.is_ok(),
        theirs.is_ok(),
        "{text:?}: subrosa {ours:?}, Cargo {theirs:?}"
    );
    if let (Ok(ours), Ok(theirs)) = (ours, theirs) {
        let mut lines = context.lines();
        let target = lines.next().unwrap_or_default();
        let cfgs: Vec<Cfg> = lines.filter_map(|line| Cfg::from_str(line).ok()).collect();
        let fact = |name: &str, value: Option<&str>| {
            Some(cfgs.iter().any(|cfg| match (cfg, value) {
                (Cfg::Name(key), None) => key == name,
                (Cfg::KeyPair(key, set), Some(value)) => key == name && set == value,
                _ => false,
            }))
        };
        assert_eq!(
            ours.holds(target, &fact),
            Some(theirs.matches(target, &cfgs)),
            "{text:?} on {target:?} with {cfgs:?}"
        );
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
