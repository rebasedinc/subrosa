//! The bytes that two runs of one compile may change, on files written by hand.

/// The names of an output directory in the first and in the second run.
const NAMES: [&[u8]; 2] = [b"out/aaaa", b"out/bbbb"];

fn difference(first: &[u8], second: &[u8]) -> Option<usize> {
    super::difference(first, second, &mut vec![NAMES.map(<[u8]>::to_vec).into()])
}

/// A 64-bit Mach-O file with the UUID `uuid`, a signature of the bytes `signature`, and `body` after its commands.
fn mach(uuid: u8, signature: u8, body: &[u8]) -> Vec<u8> {
    let end = 72 + body.len();
    let words = |words: &[u32]| words.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<_>>();
    [
        &words(&[0xfeed_facf, 0x0100_000c, 0, 2, 2, 40, 0, 0])[..],
        &words(&[0x1b, 24]),
        &[uuid; 16],
        &words(&[0x1d, 16, u32::try_from(end).unwrap(), 64]),
        body,
        &[signature; 64],
    ]
    .concat()
}

/// Contract: a second run can change only the name of its output directory, the seven letters of its session, and a
/// digest that a linker takes over them. Each other byte is a difference, and the answer names its place. Catches a
/// mask over any text of the length of a name, a digest that differs with no name to explain it, which is the one
/// trace of a changed input of a link, and a file that lost its end. Oracle: the places counted by hand.
#[test]
fn only_the_names_of_a_run_and_their_digests_can_differ() {
    let object = |session: &str| format!("app.0f.{session}.rcgu.o").into_bytes();
    assert_eq!(difference(b"one", b"one"), None);
    assert_eq!(difference(b"at out/aaaa/x", b"at out/bbbb/x"), None);
    // The letters of a name count only in that name, and only in the order of the runs.
    assert_eq!(difference(b"at put/aaaa/x", b"at put/bbbb/x"), Some(7));
    assert_eq!(difference(b"out/bbbb", b"out/aaaa"), Some(4));
    assert_eq!(difference(b"out/aaaa 1", b"out/bbbb 2"), Some(9));
    assert_eq!(difference(&object("0a1b2c3"), &object("zzzzzzz")), None);
    assert_eq!(difference(&object("0a1b2c3"), &object("zzzzzzZ")), Some(7));
    assert_eq!(difference(b"0a1b2c3.rcgu.o", b"zzzzzzz.rcgu.o"), Some(0));
    assert_eq!(difference(b"one two", b"one"), Some(3));
    let [named, other] = NAMES;
    assert_eq!(difference(&mach(1, 1, named), &mach(2, 2, other)), None);
    assert_eq!(difference(&mach(1, 1, named), &mach(2, 2, named)), Some(40));
    let changed = [other, &b"!"[..]].concat();
    let saved = [named, &b"?"[..]].concat();
    assert_eq!(difference(&mach(1, 1, &saved), &mach(2, 2, &changed)), Some(80));
    // The symbols beside a program hold its UUID and no name.
    let mut names = vec![NAMES.map(<[u8]>::to_vec).into()];
    assert_eq!(
        super::difference(&mach(1, 1, named), &mach(2, 2, other), &mut names),
        None
    );
    assert_eq!(
        super::difference(&[[1; 16], [9; 16]].concat(), &[[2; 16], [9; 16]].concat(), &mut names),
        None
    );
}

/// Contract: the ID of a split debug file follows the name of the file, so the pair of the two IDs explains both files
/// and each object that names them. Each byte beside the ID still counts. Without that pair no difference in such a file
/// is certain. Catches a false difference in each Linux library with debug data, a place that is not the ID, and a real
/// difference that counts as uncertain. Oracle: two files that rustc wrote from one source in two sessions, whose bytes
/// `cmp -l` shows.
#[test]
fn the_id_of_a_split_debug_file_follows_its_name() {
    let left = include_bytes!("../../../tests/fixtures/archive/split-left.dwo");
    let right = include_bytes!("../../../tests/fixtures/archive/split-right.dwo");
    let ids = (
        b"\x53\x2a\x51\x91\x44\x3b\x64\xd6".to_vec(),
        b"\x7c\x1e\x74\x96\x8d\x2e\xb7\x2a".to_vec(),
    );
    assert_eq!(super::split(left, right), Some(ids.clone()));
    let mut names = vec![(b"split/unit-a".to_vec(), b"split/unit-b".to_vec())];
    assert_eq!(super::difference(left, right, &mut names), Some(315));
    assert!(super::opaque(left, &names));
    names.push(ids);
    assert!(!super::opaque(left, &names));
    assert_eq!(super::difference(left, right, &mut names), None);
    let mut changed = right.to_vec();
    changed[323] += 1;
    assert_eq!(super::difference(left, &changed, &mut names), Some(323));
}
