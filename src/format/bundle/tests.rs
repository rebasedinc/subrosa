//! Conformance of the bundle of `sr test --bundle`.

use super::{Archive, Base, Bundle, File, Part, RunUnit, Unbundle, Value, read_manifest, starts};
use crate::{
    digest::B3,
    format::ci::{Item, Plan, Unit},
};

/// A bundle of one run unit: the test crate `main` of `app`, with its binary, a file of an output directory, a
/// variable from the root, and one from the target directory.
fn bundle(binary: &[u8], made: &[u8]) -> Bundle {
    let unit = Unit {
        id: B3::of(b"main"),
        package: "app".to_owned(),
        krate: "main".to_owned(),
        kind: "test".to_owned(),
        test: true,
    };
    let plan = Plan {
        subrosa: "0.1.0".to_owned(),
        shards: 1,
        head: format!("sha1:{}", "a".repeat(40)),
        overlay: B3::of(b""),
        toolchain: B3::of(b"rustc"),
        policy: vec!["test".to_owned()],
        obligations: vec![("test".to_owned(), true)],
        items: vec![Item {
            shard: 1,
            obligation: "test".to_owned(),
            weight: 5,
            context: None,
            unit: Some(unit),
        }],
    };
    let at = |base, path: &str, after: &str| Value {
        before: String::new(),
        at: Some((base, path.to_owned())),
        after: after.to_owned(),
    };
    let file = |place: &str, bytes: &[u8], executable| File {
        place: place.to_owned(),
        digest: B3::of(bytes),
        executable,
    };
    Bundle {
        plan,
        target: "s390x-unknown-linux-gnu".to_owned(),
        profile: "test".to_owned(),
        units: vec![RunUnit {
            unit: B3::of(b"main"),
            package: "app".to_owned(),
            krate: "main".to_owned(),
            kind: "test".to_owned(),
            harness: "libtest".to_owned(),
            features: vec!["loud".to_owned()],
            dir: "app".to_owned(),
            binary: "deps/main-0123".to_owned(),
            runner: Some(("tools/run".to_owned(), vec!["-q".to_owned()])),
            files: vec![
                file("deps/main-0123", binary, true),
                file("bundle/out/made", made, false),
            ],
            env: vec![
                ("CARGO_MANIFEST_DIR".to_owned(), at(Base::Root, "", "/app")),
                ("OUT_DIR".to_owned(), at(Base::Target, "bundle/out", "")),
                (
                    "CARGO_PKG_NAME".to_owned(),
                    Value {
                        before: "app".to_owned(),
                        at: None,
                        after: String::new(),
                    },
                ),
            ],
            libraries: vec!["bundle/out/lib".to_owned()],
            inventory: None,
            results: vec![B3::of(b"result")],
            replaced: vec!["replaced".to_owned()],
            identities: vec![(("app".to_owned(), "main".to_owned(), "test".to_owned()), None)],
        }],
    }
}

/// The archive of `bundle` with the file of each digest in `files`, in the order of the digests.
fn archive(bundle: &Bundle, files: &[&[u8]]) -> Vec<u8> {
    let mut files: Vec<(B3, &[u8])> = files.iter().map(|bytes| (B3::of(bytes), *bytes)).collect();
    files.sort_by_key(|(digest, _)| *digest);
    let mut archive = Archive::new(bundle, Vec::new()).unwrap();
    for (digest, bytes) in files {
        archive.file(digest, (bytes.len() as u64, &mut &bytes[..])).unwrap();
    }
    archive.finish().unwrap()
}

/// Each file of an archive, by its digest, with its bytes.
type Files = Vec<(B3, Vec<u8>)>;

/// What `reader` gives of `bytes`, fed in parts of `step` bytes: the manifest, and each file with its bytes, or why the
/// bundle is not intact.
fn unbundled_by(mut reader: Unbundle, bytes: &[u8], step: usize) -> Result<(Option<Bundle>, Files), String> {
    let (mut manifest, mut files) = (None, Vec::<(B3, Vec<u8>)>::new());
    let mut sink = |part: Part<'_>| match part {
        Part::Manifest(read) => manifest = Some(*read),
        Part::File(digest) => files.push((digest, Vec::new())),
        Part::Data(data) => files.last_mut().unwrap().1.extend_from_slice(data),
    };
    for part in bytes.chunks(step) {
        reader.read(part, &mut sink)?;
    }
    reader.finish(&mut sink)?;
    Ok((manifest, files))
}

/// What a reader of each file gives of `bytes` (see [`unbundled_by`]).
fn unbundled(bytes: &[u8], step: usize) -> Result<(Option<Bundle>, Files), String> {
    unbundled_by(Unbundle::default(), bytes, step)
}

/// Contract: the manifest of a bundle reads back to the same bundle, and its reader skips the records of each other
/// type. It refuses each fault that the doc of `read_manifest` lists. Catches a writer and a reader that disagree on a
/// key, an edited target or run unit that reads as intact, a bundle that pairs one plan with the run units of another,
/// a file that a run host writes outside its target directory, and a binary that runs from a file of an earlier bundle.
/// Oracle: the refusals of the CI plans, on records edited by hand.
#[test]
fn a_manifest_reads_back_whole_and_refuses_each_edit() {
    let bundle = bundle(b"binary", b"made");
    let manifest = super::manifest(&bundle);
    let around = format!("{{\"type\":\"build\"}}\n{manifest}");
    assert_eq!(read_manifest(around.as_bytes()), Ok(bundle.clone()));
    let refused = |edited: &str| read_manifest(edited.as_bytes()).unwrap_err();
    let header = manifest
        .lines()
        .find(|line| line.starts_with("{\"type\":\"bundle\""))
        .unwrap();
    assert_eq!(
        refused(&manifest.replace("\"shards\":1", "\"shards\":2")),
        "its digest does not match its records"
    );
    assert_eq!(refused(&manifest.replace(header, "")), "it holds no `bundle` record");
    assert_eq!(
        refused(&format!("{manifest}{header}\n")),
        "line 6 is a second `bundle` record"
    );
    assert_eq!(
        refused(&manifest.replace("\"type\":\"bundle\",\"version\":1", "\"type\":\"bundle\",\"version\":2")),
        "it is of version 2, and this subrosa reads version 1"
    );
    let other = format!("\"plan\":\"{}\"", B3::of(b"other"));
    let edited = manifest.replace(&format!("\"plan\":\"{}\"", bundle.plan.digest()), &other);
    assert_eq!(refused(&edited), "its `bundle` record names another plan");
    let unsealed = "its run units do not give the digest of its `bundle` record";
    let target = "\"target\":\"s390x-unknown-linux-gnu\"";
    assert_eq!(
        refused(&manifest.replace(target, "\"target\":\"riscv64gc-unknown-linux-gnu\"")),
        unsealed
    );
    assert_eq!(
        refused(&manifest.replace("\"dir\":\"app\"", "\"dir\":\"bpp\"")),
        unsealed
    );
    assert_eq!(
        refused(&manifest.replace("\"harness\":\"libtest\"", "\"harness\":1")),
        "line 5 is no record of a bundle"
    );
    // The writer seals each manifest, so each run unit below is of a manifest that it makes.
    let written = |edit: &dyn Fn(&mut Bundle)| {
        let mut edited = bundle.clone();
        edit(&mut edited);
        refused(&super::manifest(&edited))
    };
    let stranger = written(&|edited| edited.units[0].unit = B3::of(b"stranger"));
    assert_eq!(stranger, "run unit 1 covers no test item of the plan");
    let twice = written(&|edited| edited.units.push(edited.units[0].clone()));
    assert_eq!(twice, "run unit 2 is of the unit of an earlier one");
    for place in ["../escape", "/abs", "a//b", "a/./b", "a\\b", "C:/x"] {
        let outside = written(&|edited| edited.units[0].files[1].place = place.to_owned());
        assert_eq!(
            outside, "run unit 1 places a file outside its target directory",
            "{place}"
        );
    }
    let unplaced = written(&|edited| edited.units[0].binary = "deps/other".to_owned());
    assert_eq!(unplaced, "run unit 1 does not place its binary");
    let doubled = written(&|edited| {
        let mut other = edited.units[0].files[1].clone();
        other.digest = B3::of(b"other");
        edited.units[0].files.push(other);
    });
    assert_eq!(doubled, "two files take the place `bundle/out/made`");
}

/// Contract: an archive of a bundle gives its manifest first, then each file with its bytes, in any split of its bytes.
/// A reader of some digests gives only their files, and no byte of another file reaches it. The reader refuses each
/// fault below and keeps the refusal. Catches a manifest after a file, a file whose bytes a host places unchecked, a
/// shard that hashes each file of the other shards, and a cut bundle that runs. Oracle: the archive of the writer, and
/// copies edited by hand.
#[test]
fn an_archive_gives_its_manifest_then_each_file_and_refuses_each_fault() {
    let (binary, made) = (b"binary".as_slice(), b"made".as_slice());
    let bundle = bundle(binary, made);
    let bytes = archive(&bundle, &[binary, made]);
    assert!(starts(&bytes));
    let mut files = vec![(B3::of(binary), binary.to_vec()), (B3::of(made), made.to_vec())];
    files.sort();
    for step in [1, 7, 512, bytes.len()] {
        assert_eq!(
            unbundled(&bytes, step),
            Ok((Some(bundle.clone()), files.clone())),
            "{step}"
        );
    }
    let refused = |bytes: &[u8]| unbundled(bytes, 512).unwrap_err();
    // The first entry is no manifest: an archive of the files alone.
    let mut alone = crate::format::tar::Writer::new("bundle");
    alone.file("objects/x", false, b"x").unwrap();
    let alone = alone.finish();
    assert!(!starts(&alone));
    assert_eq!(refused(&alone), "its first entry is no manifest");
    // A file whose bytes give another digest: the same length, other bytes.
    // The manifest names `made` too, in a place, so the last match is the file.
    let at = (bytes.windows(made.len())).rposition(|window| window == made).unwrap();
    let mut changed = bytes.clone();
    changed[at] = b'M';
    let changed_file = format!("the bytes of its file `{}` give another digest", B3::of(made));
    assert_eq!(refused(&changed), changed_file);
    // A reader of the binary alone does not check the file that changed.
    let alone = Unbundle::only([B3::of(binary)].into());
    assert_eq!(
        unbundled_by(alone, &changed, 512),
        Ok((Some(bundle.clone()), vec![(B3::of(binary), binary.to_vec())]))
    );
    // A reader keeps its refusal: a later part reads no further.
    let mut reader = Unbundle::default();
    let half = changed.len() / 2;
    let mut ignore = |_: Part<'_>| {};
    let first = reader
        .read(&changed[..half], &mut ignore)
        .and_then(|()| reader.read(&changed[half..], &mut ignore));
    assert_eq!(first, Err(changed_file.clone()));
    assert_eq!(reader.read(&[0; 512], &mut ignore), Err(changed_file));
    // A cut archive ends inside an entry.
    assert_eq!(
        refused(&bytes[..bytes.len() - 1100]),
        "its archive does not read: the archive ends inside an entry"
    );
    // An entry that is no file of a bundle.
    let mut stranger = Archive::new(&bundle, Vec::new()).unwrap();
    stranger.0.file("other", false, b"x").unwrap();
    assert_eq!(
        refused(&stranger.finish().unwrap()),
        "it holds an entry that is no file of a bundle: `bundle/other`"
    );
}
