//! Derives the version of observation from the sources that observe a run.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[path = "../tracer/src/blake3.rs"]
#[rustfmt::skip]
#[expect(dead_code, reason = "the text holds each mode of BLAKE3")]
mod blake3;

/// Each source, or directory of sources, that changes what a run observes or what its output holds: the tracer and its
/// build, the supervisor of a static program, the format of a record, and the code that reads records into observed
/// sets. A source that changes neither, such as a lock or a flush, is not here.
const SOURCES: [&str; 42] = [
    "build.rs",
    "src/digest.rs",
    "src/exec/action.rs",
    "src/exec/home.rs",
    "src/exec/link.rs",
    "src/exec/link/windows.rs",
    "src/exec/mod.rs",
    "src/exec/programs.rs",
    "src/exec/run.rs",
    "src/exec/schedule.rs",
    "src/exec/shell.rs",
    "src/exec/team.rs",
    "src/exec/trace.rs",
    "src/format/archive.rs",
    "src/format/coff.rs",
    "src/format/response.rs",
    "src/format/trace.rs",
    "src/format/trace/loader.rs",
    "src/plan/actions.rs",
    "src/sys/fs.rs",
    "src/sys/fs/acl.rs",
    "src/sys/fs/listing.rs",
    "src/sys/fs/metadata.rs",
    "src/sys/fs/observed.rs",
    "src/sys/fs/tree.rs",
    "src/sys/process/case.rs",
    "src/sys/process/linux.rs",
    "src/sys/process/macos.rs",
    "src/sys/process/mod.rs",
    "src/sys/process/supervise.rs",
    "src/sys/process/unix.rs",
    "src/sys/process/windows.rs",
    "src/sys/process/windows/draft.rs",
    "src/sys/rt/tokens.rs",
    "src/sys/rt/tokens/children.rs",
    "src/sys/tracer.rs",
    "src/toolchain/backend.rs",
    "src/toolchain/lower.rs",
    // A failed Cargo query can leave no input for a later check.
    "src/view/cargo.rs",
    "src/view/mod.rs",
    "src/view/read.rs",
    "tracer/src",
];

fn main() -> Result<(), String> {
    let mut digest = blake3::IV;
    for source in SOURCES {
        let path = Path::new("..").join(source);
        println!("cargo::rerun-if-changed={}", path.display());
        let texts = texts(&path).map_err(|error| format!("cannot read `{source}`: {error}"))?;
        // A chain of compressions. The length of each file enters its blocks, so the padding is not ambiguous.
        for mut text in texts {
            let length = text.len() as u64;
            text.resize(text.len().next_multiple_of(64), 0);
            for block in text.as_chunks().0 {
                digest = blake3::compress_cv(&digest, &blake3::block_words(block), length, 64, 0);
            }
        }
    }
    let [high, low, ..] = digest.map(u64::from);
    println!("cargo::rustc-env=SUBROSA_OBSERVATION={}", high << 32 | low);
    Ok(())
}

/// The bytes of the file `path`, or of each Rust file below the directory `path`, in one order on each host.
fn texts(path: &Path) -> io::Result<Vec<Vec<u8>>> {
    if !path.is_dir() {
        return Ok(vec![fs::read(path)?]);
    }
    let mut entries: Vec<PathBuf> = (fs::read_dir(path)?.map(|entry| Ok(entry?.path()))).collect::<io::Result<_>>()?;
    entries.retain(|entry| entry.is_dir() || entry.extension().is_some_and(|extension| extension == "rs"));
    entries.sort();
    Ok((entries.iter().map(|entry| texts(entry)))
        .collect::<io::Result<Vec<_>>>()?
        .concat())
}
