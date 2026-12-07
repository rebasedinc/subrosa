use std::{fs, path::Path};

use super::Facts;
use crate::format::{
    cfg::Condition,
    json::{self, Event},
};

/// Contract: platform conditions mean what they mean to Cargo. subrosa accepts each condition that Cargo
/// accepts, and rejects the rest. With no custom cfg passed, a condition holds on each target where `cargo metadata
/// --filter-platform` keeps its dependency, and on no other. The name of a fact is an identifier. Catches grammar or
/// evaluation differences from Cargo that change crates.io dependency applicability. Catches unparseable `rustc
/// --print cfg` facts and digit-prefixed fact names. Oracle: the pinned Cargo and rustc, through `cargo xtask
/// fixtures cfg` (`tests/fixtures/cfg/SOURCE.md`), and the identifier rule of the Rust reference.
#[test]
fn conditions_hold_where_cargo_applies_them() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cfg");
    let read = |name: &str| fs::read(dir.join(name)).unwrap_or_else(|error| panic!("{name}: {error}"));
    let mut targets = Vec::new();
    for entry in fs::read_dir(&dir).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if let Some(target) = name.strip_suffix(".cfg") {
            let output = String::from_utf8(read(&name)).unwrap();
            targets.push(
                Facts::parse(target, &format!("{}\n___\n", output.trim_end()))
                    .unwrap_or_else(|| panic!("{name} does not parse")),
            );
        }
    }
    targets.sort_by(|a, b| a.target.cmp(&b.target));
    assert_eq!(
        Facts::parse("t", "9x\n___\n"),
        None,
        "a fact name that starts with a digit"
    );
    let conditions = read("conditions.jsonl");
    let mut checked = 0;
    for line in json::lines(&conditions) {
        let mut reader = line.reader().unwrap();
        let mut fields = Vec::new();
        while let Some(event) = reader.next_event().unwrap() {
            match event {
                Event::Str(text) => fields.push(Some(text.decode().into_owned())),
                Event::Null => fields.push(None),
                _ => {}
            }
        }
        let [Some(text), kept] = &fields[..] else {
            panic!("fixture line {}: {fields:?}", line.offset);
        };
        let parsed = Condition::parse(text);
        let Some(kept) = kept else {
            if let Ok(condition) = parsed {
                panic!("Cargo rejects {text:?}, but subrosa parses {condition:?}");
            }
            continue;
        };
        let condition =
            parsed.unwrap_or_else(|error| panic!("Cargo accepts {text:?}, but subrosa rejects it: {error}"));
        let kept: Vec<&str> = kept.split_whitespace().collect();
        for facts in &targets {
            let holds = condition.holds(&facts.target, &|name, value| Some(facts.has(name, value)));
            assert_eq!(
                holds,
                Some(kept.contains(&facts.target.as_str())),
                "{text} on {}",
                facts.target
            );
        }
        checked += 1;
    }
    assert_eq!(
        (targets.len(), checked),
        (5, 67),
        "fixture targets and accepted conditions"
    );
}
