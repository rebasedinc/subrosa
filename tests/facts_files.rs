//! Facts files that these tests write by hand from the format that `src/evidence/collector.rs` states.

use subrosa::evidence::collected::{Collected, Place, Target, Type};

/// The numbers of a row of each table, in the order of the file.
const WIDTHS: [usize; 12] = [6, 1, 2, 16, 6, 6, 4, 5, 4, 4, 8, 1];
/// The file of a place that a definition lacks.
const NONE: u32 = 0xffff_ffff;

/// `src/lib.rs` is at 0, `demo` at 10, `Point` at 16, `x` at 23, `Shapé` at 24, `Output` at 30 and `u32` at 36.
const TEXT: &str = "src/lib.rsdemo::Point::xShapéOutputu32";

/// A file with a row of each kind. The words of the first `DefPathHash` have the bytes from 1 to 16.
fn tables() -> [Vec<u32>; 12] {
    let hash = [0x0403_0201, 0x0807_0605, 0x0c0b_0a09, 0x100f_0e0d];
    [
        vec![0, 10, 0, 3, 0, 2],
        vec![0, 10, 24],
        // The character at 4 has two bytes and one unit. The one at 12 has four bytes and two units.
        vec![6, 1, 16, 3],
        [
            // The module `demo`, the struct `Point`, its field `x`, the trait `Shapé` of another crate, the method `x`
            // and a function.
            [&hash[..], &[0, 1, 10, 4, 10, 4, NONE, 0, 0, 0, 0, 40]].concat(),
            vec![1, 1, 1, 1, 1, 1, 16, 5, 10, 11, 0, 7, 12, 0, 0, 12],
            vec![2, 2, 2, 2, 16, 1, 23, 1, 10, 14, 0, 15, 16, 0, 15, 21],
            vec![3, 3, 3, 3, 5, 0, 24, 6, 24, 6, NONE, 0, 0, NONE, 0, 0],
            vec![4, 4, 4, 4, 10, 1, 23, 1, 10, 14, 0, 25, 26, 0, 22, 28],
            vec![5, 5, 5, 5, 9, 1, 10, 4, 10, 4, 0, 30, 34, 0, 27, 36],
        ]
        .concat(),
        // The field `x` in the struct, and a call of the binding in the method.
        vec![0, 15, 16, 2, 1, 0, 0, 20, 21, 6, 4, 1],
        vec![0, 26, 27, 36, 3, 3],
        vec![0, 16, 5, 1],
        [
            [0, 0, 0, 0, 0],
            [1, 3, 0, 0, 0],
            [7, 0, 0, 0, 0],
            [8, 10, 0, 0, 0],
            [2, 1, 0, 0, 2],
            [3, 2, 0, 0, 0],
            [4, 3, 1, 0, 0],
            [5, 3, 0, 0, 0],
            [6, 3, 0, 0, 0],
            [9, 0, 0, 2, 2],
            [10, 1, 3, 4, 2],
            [11, 1, 0, 6, 5],
            [8, 18, 0, 0, 0],
        ]
        .concat(),
        vec![4, 1, 3, 1, 5, 0, 0, 0],
        vec![1, 2, 3, 1],
        vec![4, 4, 7, 4, 6, 1, 0, 0, 0, 4, 0, 0, 0, 0, 11, 1],
        vec![3, 0, 3, 5, 30, 6, 3, 3, 30, 6, 3, 4],
    ]
}

/// The bytes of a file with `tables` and `text`.
fn file(tables: &[Vec<u32>; 12], text: &[u8]) -> Vec<u8> {
    let number = |number: usize| u32::try_from(number).unwrap();
    let counts = tables
        .iter()
        .zip(WIDTHS)
        .map(|(rows, width)| number(rows.len() / width));
    let numbers = [5].into_iter().chain(counts).chain([number(text.len())]);
    let numbers = numbers.chain(tables.iter().flatten().copied());
    let bytes = numbers.flat_map(u32::to_le_bytes);
    b"sr-facts"
        .iter()
        .copied()
        .chain(bytes)
        .chain(text.iter().copied())
        .collect()
}

/// Contract: a reader takes each row of a facts file as the format states it. Oracle: rows that the test writes by hand
/// from that text. Catches a wrong order or width of a table, a wrong byte order, and a lost shift of a target, a trait
/// or a visibility.
#[test]
fn a_facts_file_reads_in_place() {
    let facts = Collected::decode(file(&tables(), TEXT.as_bytes())).unwrap();
    let place = |start, end| Some(Place { file: 0, start, end });

    let lines = facts.files().next().unwrap();
    assert_eq!((facts.files().len(), lines.name), (1, "src/lib.rs"));
    // The line, its bytes and its UTF-16 units before each byte.
    let points = [0, 6, 9, 10, 16, 30].map(|at| lines.point(at));
    assert_eq!(
        points,
        [(0, 0, 0), (0, 6, 5), (0, 9, 8), (1, 0, 0), (1, 6, 4), (2, 6, 6)]
    );

    let definitions = facts.definitions();
    let first = definitions.at(0);
    assert_eq!(first.id, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
    let kinds: Vec<_> = (definitions.clone())
        .map(|held| (held.kind, held.local, held.name, held.path))
        .collect();
    assert_eq!(
        kinds,
        [
            ("module", true, "demo", "demo"),
            ("struct", true, "Point", "demo::Point"),
            ("field", true, "x", "demo::Point::x"),
            ("trait", false, "Shapé", "Shapé"),
            ("method", true, "x", "demo::Point::x"),
            ("function", true, "demo", "demo"),
        ]
    );
    let places: Vec<_> = definitions.map(|held| (held.name_place, held.head)).collect();
    assert_eq!(places[..2], [(None, place(0, 40)), (place(7, 12), place(0, 12))]);
    assert_eq!(places[3], (None, None));

    let references: Vec<_> = (facts.references())
        .map(|held| (Some(held.place), held.target, held.owner, held.call))
        .collect();
    assert_eq!(
        references,
        [
            (place(15, 16), Target::Definition(2), 1, false),
            (place(20, 21), Target::Binding(0), 4, true),
        ]
    );
    let bindings: Vec<_> = facts
        .bindings()
        .map(|held| (Some(held.place), held.ty, held.typed))
        .collect();
    assert_eq!(bindings, [(place(26, 27), "u32", 3)]);
    let exports: Vec<_> = facts
        .exports()
        .map(|held| (held.parent, held.name, held.target))
        .collect();
    assert_eq!(exports, [(0, "Point", 1)]);
    let functions: Vec<_> = facts
        .functions()
        .map(|held| (held.def, held.method, held.output, held.visibility))
        .collect();
    assert_eq!(functions, [(4, true, 3, 1), (5, false, 0, 0)]);
    let fields: Vec<_> = facts
        .fields()
        .map(|held| (held.holder, held.def, held.ty, held.visibility))
        .collect();
    assert_eq!(fields, [(1, 2, 3, 1)]);

    let associated = |types: subrosa::evidence::collected::Rows<'_, _>| -> Vec<(u32, String, u32)> {
        types
            .map(|held: subrosa::evidence::collected::Associated<'_>| (held.of, held.name.to_owned(), held.ty))
            .collect()
    };
    let types: Vec<_> = (facts.types())
        .map(|ty| match ty {
            Type::Unknown => "unknown".to_owned(),
            Type::Param(index) => format!("param {index}"),
            Type::Adt(def, args) => format!("adt {def} {:?}", args.collect::<Vec<_>>()),
            Type::Ref(mutable, ty) => format!("ref {mutable} {ty}"),
            Type::Ptr(mutable, ty) => format!("ptr {mutable} {ty}"),
            Type::Slice(ty) => format!("slice {ty}"),
            Type::Array(ty) => format!("array {ty}"),
            Type::Str => "str".to_owned(),
            Type::Primitive(name) => name.to_owned(),
            Type::Tuple(types) => format!("tuple {:?}", types.collect::<Vec<_>>()),
            Type::Projection(ty, of, name) => format!("projection {ty} {of} {name}"),
            Type::Bounds(traits, types) => format!("bounds {:?} {:?}", traits.collect::<Vec<_>>(), associated(types)),
        })
        .collect();
    assert_eq!(
        types,
        [
            "unknown",
            "param 3",
            "str",
            "u32",
            "adt 1 [3, 0]",
            "ref false 2",
            "ptr true 3",
            "slice 3",
            "array 3",
            "tuple [3, 5]",
            "projection 1 3 Output",
            "bounds [3] [(3, \"Output\", 3)]",
            "!",
        ]
    );
    let impls: Vec<_> = (facts.impls())
        .map(|held| {
            let (bounds, items): (Vec<_>, Vec<_>) = (held.bounds.collect(), held.items.collect());
            (held.of, held.this, associated(held.types), bounds, items)
        })
        .collect();
    assert_eq!(
        impls,
        [
            (Some(3), 4, vec![(3, "Output".to_owned(), 3)], vec![3], vec![]),
            (None, 4, vec![], vec![], vec![4]),
        ]
    );
}

/// Contract: a reader refuses a file that a damage or another version of the collector left, with the first bad row. No
/// input stops the process, and no row names something that the file lacks. Each case changes one number of a good file.
/// Catches a missing check of an index, a range, an order or a character of the text.
#[test]
fn a_damaged_facts_file_names_its_damage() {
    let decode = |bytes| Collected::decode(bytes).err().map(|damage| damage.to_string());
    let good = file(&tables(), TEXT.as_bytes());
    let format = Some("the facts file has another format".to_owned());
    let length = Some("the facts file does not have the length that it states".to_owned());
    let edited = |at: usize, byte: u8| {
        let mut bytes = good.clone();
        bytes[at] = byte;
        decode(bytes)
    };
    assert_eq!(decode(Vec::new()), format);
    assert_eq!(decode(good[..63].to_vec()), format);
    assert_eq!(edited(0, b'S'), format);
    assert_eq!(edited(8, 4), format);
    assert_eq!(decode(good[..good.len() - 1].to_vec()), length);
    assert_eq!(decode([&good[..], b" "].concat()), length);
    // The high byte of the count of files.
    assert_eq!(edited(15, 0xff), length);
    assert_eq!(
        edited(good.len() - 1, 0xff),
        Some("the text of the facts file is not UTF-8".to_owned())
    );

    // The table, the row and the number in it, its new value, and the row that the damage names.
    for (table, row, at, value, named) in [
        (0, 0, 1, 40, "file 0"),
        (0, 0, 0, NONE, "file 0"),
        (0, 0, 3, 4, "file 0"),
        (0, 0, 5, 3, "file 0"),
        (1, 1, 0, 0, "file 0"),
        (1, 2, 0, 10, "file 0"),
        (2, 1, 0, 8, "file 0"),
        (2, 1, 1, 1, "file 0"),
        (2, 1, 1, 4, "file 0"),
        (3, 1, 4, 18, "definition 1"),
        (3, 1, 5, 2, "definition 1"),
        (3, 1, 7, 100, "definition 1"),
        // The range ends inside the last character of `Shapé`.
        (3, 3, 9, 5, "definition 3"),
        (3, 1, 10, 1, "definition 1"),
        (3, 1, 14, 13, "definition 1"),
        (4, 0, 0, 1, "reference 0"),
        (4, 0, 0, NONE, "reference 0"),
        (4, 1, 3, 7, "reference 1"),
        (4, 0, 4, 6, "reference 0"),
        (4, 0, 5, 2, "reference 0"),
        (4, 1, 1, 14, "reference 1"),
        (5, 0, 2, 25, "binding 0"),
        (5, 0, 4, 9, "binding 0"),
        (5, 0, 5, 13, "binding 0"),
        (6, 0, 0, 6, "export 0"),
        (6, 0, 2, NONE, "export 0"),
        (6, 0, 3, 6, "export 0"),
        (7, 0, 0, 12, "type 0"),
        (7, 3, 1, 19, "type 3"),
        (7, 4, 1, 6, "type 4"),
        (7, 4, 4, 13, "type 4"),
        // The first argument of type 4 is type 4.
        (11, 0, 0, 4, "type 4"),
        (7, 5, 1, 5, "type 5"),
        (7, 6, 2, 2, "type 6"),
        (7, 7, 1, 7, "type 7"),
        (7, 10, 2, 6, "type 10"),
        (7, 10, 4, 1, "type 10"),
        (7, 11, 1, 6, "type 11"),
        (7, 11, 4, 4, "type 11"),
        (8, 1, 0, 4, "function 1"),
        (8, 0, 1, 2, "function 0"),
        (8, 0, 2, 13, "function 0"),
        (8, 0, 3, 7, "function 0"),
        (9, 0, 0, 6, "field 0"),
        (9, 0, 2, 13, "field 0"),
        (10, 0, 0, 7, "impl 0"),
        (10, 0, 1, 13, "impl 0"),
        (10, 0, 3, 3, "impl 0"),
        (10, 0, 5, 7, "impl 0"),
        (11, 11, 0, 6, "impl 1"),
    ] {
        let mut tables = tables();
        tables[table][row * WIDTHS[table] + at] = value;
        let found = decode(file(&tables, TEXT.as_bytes()));
        assert_eq!(
            found,
            Some(format!("{named} of the facts file is not valid")),
            "{table} {row} {at} {value}"
        );
    }
}
