//! A facts file that passes its check reads to its last row, and each row that a row names exists. So no damaged file
//! stops a process. The seed is the file of `tests/facts_files.rs`, which has a row of each kind.

#![no_main]

use subrosa::evidence::collected::{Collected, Target};

fn run(data: &[u8]) {
    let Ok(facts) = Collected::decode(data.to_vec()) else {
        return;
    };
    let (files, definitions, bindings) = (facts.files(), facts.definitions(), facts.bindings());
    let def = |index| assert!(definitions.get(index).is_some());
    for place in (definitions.clone())
        .flat_map(|held| [held.name_place, held.head])
        .flatten()
    {
        let file = files.at(place.file);
        assert!(file.point(place.start) <= file.point(place.end));
    }
    let mut last = (0, 0);
    for held in facts.references() {
        def(held.owner);
        match held.target {
            Target::Definition(index) => def(index),
            Target::Binding(index) => assert!(bindings.get(index).is_some()),
        }
        let place = (held.place.file, held.place.start);
        assert!(last <= place);
        last = place;
    }
    for held in facts.exports() {
        def(held.parent);
        def(held.target);
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
