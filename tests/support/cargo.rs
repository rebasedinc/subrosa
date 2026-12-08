//! The pinned Cargo: the oracle of each test that compares subrosa with Cargo. Under subrosa, `CARGO` names subrosa, so
//! no such test reads it.

pub(crate) fn path() -> String {
    let cargo = std::path::Path::new(super::pinned::sysroot()).join("bin");
    let cargo = cargo.join(format!("cargo{}", std::env::consts::EXE_SUFFIX));
    cargo.to_str().unwrap().to_owned()
}

/// The pinned Cargo, as a consumer of a package runs it.
pub(crate) fn consumer(dir: &std::path::Path, home: &std::path::Path) -> std::process::Command {
    selected(dir, home, std::path::Path::new(super::pinned::sysroot()))
}

/// The Cargo and the rustc of `sysroot`, with the home `home` and only the variables of the host that Cargo reads.
/// It runs no wrapper of rustc that a configuration above `dir` names. A server that `sccache` starts keeps the
/// temporary directory of the test case, which `sr test` removes, and then each compile through that server fails.
pub(crate) fn selected(
    dir: &std::path::Path,
    home: &std::path::Path,
    sysroot: &std::path::Path,
) -> std::process::Command {
    let mut cargo = std::process::Command::new(sysroot.join(format!("bin/cargo{}", std::env::consts::EXE_SUFFIX)));
    cargo.current_dir(dir).env_clear();
    host(&mut cargo);
    let rustc = sysroot.join(format!("bin/rustc{}", std::env::consts::EXE_SUFFIX));
    cargo
        .env("CARGO_HOME", home)
        .env("RUSTC", rustc)
        .env("RUSTC_WRAPPER", "");
    cargo
}

/// Copies the host variables that the compiler and its tools need.
pub(crate) fn host(command: &mut std::process::Command) {
    for name in [
        "HOME",
        "USERPROFILE",
        "PATH",
        "TMPDIR",
        "SystemRoot",
        "SystemDrive",
        "TEMP",
        "TMP",
        "ProgramData",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "LOCALAPPDATA",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
}
