//! VCS fuzz target: the readers of the output of git that subrosa reads (`ls-tree -r -z` and `cat-file --batch`) and of
//! `.gitmodules`. No input panics. An output of `cat-file --batch` gives the same entries and the same outcome in two
//! cuts of its chunks.

#![no_main]

use subrosa::vcs::{Batch, Entry, Kind, Listed, listing, modules};

fn listed() -> Vec<Listed> {
    let entry = |kind, object: char, path: &str| Listed {
        kind,
        object: object.to_string().repeat(40),
        path: path.as_bytes().to_vec(),
    };
    vec![
        entry(Kind::File(false), 'e', ".gitmodules"),
        entry(Kind::File(true), 'a', "x"),
        entry(Kind::Gitlink, 'c', "y"),
        entry(Kind::Symlink, 'b', "z"),
    ]
}

/// Each entry as its debug text with the bytes of its file, and the revision of the outcome or the error.
type Read = (Vec<(String, Vec<u8>)>, Result<Option<String>, String>);

/// The entries and the outcome of `output` fed in chunks of `cut` bytes, with the bytes of each file joined.
fn read(output: &[u8], cut: usize) -> Read {
    let mut kept: Vec<(String, Vec<u8>)> = Vec::new();
    let mut keep = |entry: Entry<'_>| {
        match entry {
            Entry::Data(bytes) => kept
                .last_mut()
                .expect("a file before its bytes")
                .1
                .extend_from_slice(bytes),
            entry => kept.push((format!("{entry:?}"), Vec::new())),
        }
        Ok::<(), ()>(())
    };
    let mut batch = Batch::new(listed());
    let mut fed = Ok(());
    for chunk in output.chunks(cut) {
        fed = batch.feed(chunk, &mut keep);
        if fed.is_err() {
            break;
        }
    }
    let outcome = fed.and_then(|()| {
        batch
            .finish(&mut keep)
            .map(|outcome| outcome.revision.map(|r| r.to_string()))
    });
    (kept, outcome.map_err(|fed| format!("{fed:?}")))
}

fn run(data: &[u8]) {
    let Some((&choice, rest)) = data.split_first() else {
        return;
    };
    match choice % 3 {
        0 => drop(listing(rest)),
        1 => drop(modules::read(rest)),
        _ => {
            let whole = read(rest, rest.len().max(1));
            let cut = 1 + usize::from(choice / 3) % 7;
            assert_eq!(read(rest, cut), whole, "a cut of {cut} bytes changed the entries");
        }
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
