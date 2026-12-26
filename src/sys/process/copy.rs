//! The signed copy of a program that macOS protects. dyld loads no library in such a program. So the shell of a
//! `configure` script would leave no record, and its build script would run again in each build. The tracer starts a copy
//! in its place. When the store has none, the tracer starts subrosa with `--sr-copy`, which makes the copy and runs it.

use std::{
    ffi::OsString,
    fs, io,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
};

use super::macos::macho;
use crate::sys::tracer;

/// Private arguments select this role.
const COPY: &str = "--sr-copy";
pub(crate) const COPIES: &str = "SUBROSA_TRACE_COPIES";

/// Makes the copy that `args` name and runs it in place of this process, with the entry of the environment that loads the
/// tracer. A program that takes no copy runs itself, and leaves no record. `None` for another role.
pub fn enter(args: &[OsString]) -> Option<ExitCode> {
    let [role, loader, copy, program, name, rest @ ..] = args else {
        return None;
    };
    if role != COPY {
        return None;
    }
    let made = make(Path::new(program), Path::new(copy), |_| true).is_ok() && executable(Path::new(copy));
    let mut command = Command::new(if made { copy } else { program });
    command.arg0(name).args(rest);
    if let Some((name, library)) = loader.to_str().and_then(|entry| entry.split_once('=')).filter(|_| made) {
        command.env(name, library);
    }
    let error = command.exec();
    eprintln!("subrosa: cannot start `{}`: {error}", Path::new(program).display());
    Some(ExitCode::from(127))
}

/// The directory of the copies in the store `store`. `None` on a host where a copy does not run with `library`, so each
/// protected program there runs itself.
pub(crate) fn copies(store: &Path, library: &Path) -> Option<PathBuf> {
    let dir = store.join(crate::store::programs()?);
    let probe = dir.join("true");
    if !probe.exists() {
        let runs = |copy: &Path| succeeds(Command::new(copy).env(tracer::PRELOAD, library));
        make(Path::new("/usr/bin/true"), &probe, runs).ok()?;
    }
    executable(&probe).then_some(dir)
}

/// Signs `file` with no identity, as the linker signs each program that it makes.
fn sign(file: &Path) -> bool {
    succeeds(
        Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(file)
            .env_clear(),
    )
}

/// Writes the signed copy of `program` at `copy`. A program that takes none, or whose copy `runs` refuses, gets a file
/// there that nobody can execute.
fn make(program: &Path, copy: &Path, runs: impl FnOnce(&Path) -> bool) -> io::Result<()> {
    let dir = copy.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    let part = dir.join(format!(".{}", std::process::id()));
    let bytes = image(&fs::read(program)?).ok_or(io::ErrorKind::InvalidData)?;
    fs::write(&part, &bytes)?;
    let mode = |mode| fs::set_permissions(&part, fs::Permissions::from_mode(mode));
    mode(0o755)?;
    if !(faithful(program, &bytes) && sign(&part) && runs(&part)) {
        fs::write(&part, "")?;
        mode(0o644)?;
    }
    fs::rename(&part, copy)
}

/// The part of the program `bytes` for the processor of the host. On Apple silicon it gets the CPU subtype `arm64`, which
/// the tracer has too: the kernel of macOS 26 runs no `arm64e` program that Apple did not sign. In an `arm64` process, the
/// instructions that sign and check an address do nothing.
fn image(bytes: &[u8]) -> Option<Vec<u8>> {
    let word = |at: usize| Some(u32::from_be_bytes(*bytes.get(at..)?.first_chunk()?));
    let mut part = bytes;
    if word(0)? == 0xCAFE_BABE {
        // An entry holds the CPU type, the CPU subtype, the place, and the length of its part.
        let at = (8..macho::BYTES)
            .step_by(20)
            .find(|&at| word(at) == Some(macho::HOST))?;
        part = bytes.get(word(at + 8)? as usize..)?.get(..word(at + 12)? as usize)?;
    }
    let mut part = part.to_vec();
    if cfg!(target_arch = "aarch64") {
        part.get_mut(8..12)?.fill(0);
    }
    Some(part)
}

/// Whether a copy of `program` does what the program does. A copy has no entitlement and another path. The programs that
/// select a tool of Xcode use only the last name of their path. `xcrun` runs itself, because a build script keys its
/// answer (`Look::Sdk`).
fn faithful(program: &Path, bytes: &[u8]) -> bool {
    let holds = |text: &[u8]| bytes.windows(text.len()).any(|bytes| bytes == text);
    let placed = holds(b"_NSGetExecutablePath\0") || holds(b"_proc_pidpath\0");
    // The magic numbers of the entitlements in a signature: the property list and its DER form.
    let entitled = holds(&[0xFA, 0xDE, 0x71, 0x71]) || holds(&[0xFA, 0xDE, 0x71, 0x72]);
    !entitled && (!placed || holds(b"_xcselect_invoke_xcrun\0")) && !program.ends_with("xcrun")
}

fn executable(file: &Path) -> bool {
    fs::metadata(file).is_ok_and(|file| file.permissions().mode() & 0o100 != 0)
}

/// Whether `command` succeeds. The tracer of an outer run gets no event of it (`sys::tracer`).
fn succeeds(command: &mut Command) -> bool {
    let leaving = tracer::leaving();
    if let Some(name) = &leaving {
        command.env("SUBROSA_TRACE", name);
    }
    let quiet = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let succeeds = quiet.status().is_ok_and(|status| status.success());
    if let Some(name) = &leaving {
        tracer::left(name);
    }
    succeeds
}
