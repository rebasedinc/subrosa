//! A facts file that passes its check reads to its last row, and each row that a row names exists. So no damaged file
//! stops a process. The seed is the file of `tests/facts_files.rs`, which has a row of each kind.

#![no_main]

use subrosa::evidence::collected::{Collected, Target, Type};

fn run(data: &[u8]) {
    let Ok(facts) = Collected::decode(data.to_vec()) else {
        return;
    };
    let (files, definitions, bindings, types) = (facts.files(), facts.definitions(), facts.bindings(), facts.types());
    let def = |index| assert!(definitions.get(index).is_some());
    let ty = |index| assert!(types.get(index).is_some());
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
    bindings.clone().for_each(|held| ty(held.typed));
    for held in facts.exports() {
        def(held.parent);
        def(held.target);
    }
    // A type names only types before it, so a reader that follows its parts ends.
    for (index, held) in (0..).zip(types.clone()) {
        match held {
            Type::Adt(of, args) => {
                def(of);
                assert!(args.into_iter().all(|part| part < index));
            }
            Type::Tuple(parts) => assert!(parts.into_iter().all(|part| part < index)),
            Type::Projection(part, of, _) => {
                def(of);
                assert!(part < index);
            }
            Type::Bounds(traits, parts) => {
                traits.for_each(def);
                assert!(parts.into_iter().all(|held| held.ty < index));
            }
            Type::Ref(_, part) | Type::Ptr(_, part) | Type::Slice(part) | Type::Array(part) => assert!(part < index),
            Type::Unknown | Type::Param(_) | Type::Str | Type::Primitive(_) => {}
        }
    }
    for held in facts.functions() {
        def(held.def);
        ty(held.output);
    }
    for held in facts.fields() {
        def(held.holder);
        def(held.def);
        ty(held.ty);
    }
    for held in facts.impls() {
        (held.of.into_iter().chain(held.bounds).chain(held.items)).for_each(def);
        ty(held.this);
        held.types.for_each(|held| {
            def(held.of);
            ty(held.ty);
        });
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
