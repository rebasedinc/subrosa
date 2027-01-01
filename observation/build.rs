//! Derives the version of observation from the sources that observe a run.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[path = "../tracer/src/blake3.rs"]
#[rustfmt::skip]
#[expect(dead_code, reason = "the text holds each mode of BLAKE3")]
mod blake3;

/// These files and the Rust sources under `tracer/src` determine what a run observes and records.
/// Include each reader that converts records to observed sets. Exclude unrelated changes such as lock handling.
const SOURCES: [&str; 51] = [
    "build.rs",
    "src/digest.rs",
    "src/exec/action.rs",
    "src/exec/fmt.rs",
    "src/exec/home.rs",
    "src/exec/library.rs",
    "src/exec/link.rs",
    "src/exec/link/windows.rs",
    "src/exec/mod.rs",
    "src/exec/programs.rs",
    "src/exec/reuse.rs",
    "src/exec/run.rs",
    "src/exec/runner/launch.rs",
    "src/exec/schedule.rs",
    "src/exec/shell.rs",
    "src/exec/team.rs",
    "src/exec/trace.rs",
    "src/format/archive.rs",
    "src/format/coff.rs",
    "src/format/response.rs",
    "src/format/team.rs",
    "src/format/trace.rs",
    "src/format/trace/loader.rs",
    "src/plan/actions.rs",
    "src/project/fmt.rs",
    "src/project/rustflags.rs",
    "src/store/team.rs",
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
    "src/toolchain/facts.rs",
    "src/toolchain/lower.rs",
    "src/toolchain/mod.rs",
    // A failed Cargo query can leave no input for a later check.
    "src/view/cargo.rs",
    "src/view/mod.rs",
    "src/view/read.rs",
];

fn main() -> Result<(), String> {
    let input = |source: &str| {
        let path = Path::new("..").join(source);
        println!("cargo::rerun-if-changed={}", path.display());
        path
    };
    let files = SOURCES.map(input);
    let mut tracer = Vec::new();
    sources(&input("tracer/src"), &mut tracer).map_err(|error| format!("cannot read `tracer/src`: {error}"))?;
    tracer.sort_unstable();
    let mut digest = blake3::IV;
    for path in files.into_iter().chain(tracer) {
        let text = fs::read(&path).map_err(|error| format!("cannot read `{}`: {error}", path.display()))?;
        let (blocks, tail) = text.as_chunks::<64>();
        let mut last = [0; 64];
        last[..tail.len()].copy_from_slice(tail);
        // Each block includes the file length. Only an incomplete block needs padding.
        for block in blocks.iter().chain((!tail.is_empty()).then_some(&last)) {
            digest = blake3::compress_cv(&digest, &blake3::block_words(block), text.len() as u64, 64, 0);
        }
    }
    let [high, low, ..] = digest.map(u64::from);
    println!("cargo::rustc-env=SUBROSA_OBSERVATION={}", high << 32 | low);
    Ok(())
}

/// Use the directory entry type when available. Follow links as the compiler does.
fn sources(dir: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() || (kind.is_symlink() && path.is_dir()) {
            sources(&path, files)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
    Ok(())
}
