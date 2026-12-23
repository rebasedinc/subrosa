//! Compile the tracer for the host tools that each release can run.
//! Linux releases embed a glibc tracer and a musl tracer for the release architecture.
//! A static executable can trace dynamic children. An outer tracer cannot enter a static executable.
//! Linux links with the pinned Rust linker and ABI stubs. The glibc stubs cap symbol versions at 2.17.
//! Windows uses the Rust linker. macOS uses the Xcode compiler driver.

use std::{
    env,
    ffi::OsString,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Each symbol of `libc.so.6` that the Linux tracer imports, by its version on x86_64.
const LIBC: [(&str, &[&str]); 6] = [
    (
        "GLIBC_2.2.5",
        &[
            "__errno_location",
            "abort",
            "bcmp",
            "dl_iterate_phdr",
            "environ",
            "fcntl",
            "fileno",
            "flock",
            "ftruncate",
            "getcwd",
            "getpeername",
            "getpid",
            "getrlimit",
            "getsockname",
            "getsockopt",
            "lseek",
            "madvise",
            "memmove",
            "memset",
            "mmap",
            "munmap",
            "posix_spawnattr_destroy",
            "posix_spawnattr_init",
            "posix_spawnattr_setflags",
            "posix_spawnattr_setsigdefault",
            "posix_spawnattr_setsigmask",
            "pread",
            "read",
            "sigaction",
            "sigprocmask",
            "strlen",
            "waitpid",
        ],
    ),
    ("GLIBC_2.3", &["fgetxattr"]),
    ("GLIBC_2.3.2", &["__register_atfork"]),
    ("GLIBC_2.10", &["fallocate"]),
    ("GLIBC_2.14", &["memcpy"]),
    ("GLIBC_2.16", &["getauxval"]),
];

/// Each symbol of `libdl.so.2` that the Linux tracer imports, by its version on x86_64.
const LIBDL: [(&str, &[&str]); 1] = [("GLIBC_2.2.5", &["dlclose"])];

/// The variable that names the directory of the linker reports. Only a release build sets it.
const LINKS: &str = "SUBROSA_LINKS";

const FLAGS: [&str; 14] = [
    "--crate-name",
    "sr_tracer",
    "--crate-type",
    "cdylib",
    "--edition",
    "2024",
    "--cap-lints",
    "allow",
    "-C",
    "panic=abort",
    "-C",
    "opt-level=2",
    "-C",
    "debuginfo=0",
];

fn main() {
    if let Err(error) = build() {
        eprintln!("error: cannot build the tracer of `sr`: {error}");
        std::process::exit(1);
    }
}

/// Writes the library of the target of `sr` to `OUT_DIR/tracer`, empty when the target has none. Gives its target to
/// the compile of `sr` as `SUBROSA_TRACER_HOST`.
fn build() -> Result<(), String> {
    println!("cargo::rerun-if-changed=tracer/src");
    println!("cargo::rerun-if-changed=src/format/trace.rs");
    let out = PathBuf::from(variable("OUT_DIR")?);
    let library = out.join("tracer");
    let arch = variable("CARGO_CFG_TARGET_ARCH")?;
    let os = variable("CARGO_CFG_TARGET_OS")?;
    let abi = variable("CARGO_CFG_TARGET_ENV")?;
    let target = match (os.as_str(), arch.as_str(), abi.as_str()) {
        ("linux", "x86_64" | "aarch64", "gnu" | "musl") => format!("{arch}-unknown-linux-gnu"),
        ("macos", "aarch64", _) => "aarch64-apple-darwin".to_owned(),
        ("windows", "x86_64", _) => "x86_64-pc-windows-msvc".to_owned(),
        _ => String::new(),
    };
    println!("cargo::rustc-env=SUBROSA_TRACER_HOST={target}");
    println!("cargo::rerun-if-env-changed={LINKS}");
    if target.is_empty() {
        return fs::write(&library, b"").map_err(|error| format!("cannot write `{}`: {error}", library.display()));
    }
    if let Some(option) = report(&target, "sr") {
        // A compiler driver starts the linker of `sr` for glibc. `sr` for musl and each tracer start theirs directly.
        let driver = if abi == "gnu" { "-Wl," } else { "" };
        println!("cargo::rustc-link-arg-bin=sr={driver}{option}");
    }
    if os == "linux" {
        tracer(&target, &arch, &out, &out.join("tracer-musl"), true)?;
    }
    tracer(&target, &arch, &out, &library, false)
}

/// Compiles the tracer for one target with the pinned toolchain.
fn tracer(target: &str, arch: &str, out: &Path, library: &Path, musl: bool) -> Result<(), String> {
    let rustc = variable("RUSTC")?;
    let source = Path::new(&variable("CARGO_MANIFEST_DIR")?).join("tracer/src");
    // The library names no directory of the checkout, so each checkout gives the same bytes.
    let mut remap = OsString::from("--remap-path-prefix=");
    remap.push(&source);
    remap.push("=tracer/src");
    let mut compile = Command::new(&rustc);
    compile
        .env("SUBROSA_OBSERVATION", observation()?)
        .args(FLAGS)
        .args(["--target", target])
        .arg(remap)
        .arg("-o")
        .arg(library);
    if target.ends_with("-apple-darwin") {
        // Use the target linker or the compiler path that the build runner resolved for this target.
        // A nested rustc otherwise runs the system cc, which can require arm64e on an Arm64 host.
        let cc = format!("CC_{target}");
        println!("cargo::rerun-if-env-changed={cc}");
        let target_cc = || env::var_os(cc).filter(|driver| Path::new(driver).is_file());
        if let Some(linker) = env::var_os("RUSTC_LINKER")
            .filter(|driver| !driver.is_empty())
            .or_else(target_cc)
        {
            let mut flag = OsString::from("linker=");
            flag.push(linker);
            compile.arg("-C").arg(flag);
        }
        // rustc strips a library with the `rust-objcopy` of the sysroot, a program that loads libLLVM. The linker
        // drops the local symbols with `-x`, as that strip does, and starts no program. The install name of a library
        // is its path, unless the link names another.
        compile.args([
            "-C",
            "link-arg=-Wl,-x",
            "-C",
            "link-arg=-Wl,-install_name,@rpath/libsr_tracer.dylib",
        ]);
    } else {
        let lld = lld(&rustc)?;
        let mut linker = OsString::from("linker=");
        linker.push(&lld);
        compile.args(["-C", "strip=symbols", "-C"]).arg(linker);
        if target.ends_with("-windows-msvc") {
            // Each import is a `raw-dylib`, so the link takes no library of MSVC. It writes no PDB, which names the
            // directory of the build, and the time in its header is a digest of the library.
            compile.args(["-C", "linker-flavor=lld-link", "-C", "link-arg=/NODEFAULTLIB"]);
            compile.args(["-C", "link-arg=/DEBUG:NONE", "-C", "link-arg=/Brepro"]);
        } else {
            let stubs = out.join(if musl { "musl" } else { "glibc" });
            fs::create_dir_all(&stubs).map_err(|error| format!("cannot create `{}`: {error}", stubs.display()))?;
            let aarch64 = arch == "aarch64";
            if musl {
                compile.args(["--cfg", "subrosa_musl"]);
                let mut symbols: Vec<_> = LIBC
                    .iter()
                    .flat_map(|(_, names)| names.iter().copied())
                    .filter(|&name| name != "__register_atfork")
                    .collect();
                symbols.extend(["pthread_atfork", "dlclose"]);
                stub(&lld, &stubs, ("libc.so", "libc"), &[("", &symbols)], aarch64)?;
            } else {
                // glibc calls this initializer before the executable's preinit array and other libraries.
                compile.args(["-C", "link-arg=-zinitfirst"]);
                stub(&lld, &stubs, ("libc.so.6", "libc"), &LIBC, aarch64)?;
                stub(&lld, &stubs, ("libdl.so.2", "libdl"), &LIBDL, aarch64)?;
            }
            let mut search = OsString::from("native=");
            search.push(&stubs);
            compile
                .args(["-C", "linker-flavor=ld.lld", "-C", "link-arg=-zdefs", "-L"])
                .arg(search);
        }
    }
    let name = if musl { "tracer-musl" } else { "tracer" };
    let report = report(target, name);
    if let Some(option) = &report {
        compile.args(["-C", &format!("link-arg={option}")]);
    }
    run(compile.arg(source.join("lib.rs")))?;
    if report.is_some() {
        let copy = Path::new(&variable(LINKS)?).join(name);
        fs::copy(library, &copy).map_err(|error| format!("cannot write `{}`: {error}", copy.display()))?;
    }
    Ok(())
}

/// The option that makes the linker of `target` list each file that it reads in `<name>.files` of the directory
/// [`LINKS`]. `cargo xtask dist build` checks the lists.
fn report(target: &str, name: &str) -> Option<String> {
    let file = Path::new(&env::var_os(LINKS)?).join(format!("{name}.files"));
    let option = if target.ends_with("-windows-msvc") {
        "/REPRODUCE:"
    } else if target.ends_with("-apple-darwin") {
        "-Wl,-dependency_info,"
    } else {
        "--dependency-file="
    };
    Some(format!("{option}{}", file.display()))
}

/// The version of observation of `sr`: the value of `OBSERVATION` in `src/format/trace.rs`, which the tracer takes for
/// the version of each nested subrosa that gives it observations.
fn observation() -> Result<String, String> {
    let path = Path::new(&variable("CARGO_MANIFEST_DIR")?).join("src/format/trace.rs");
    let text = fs::read_to_string(&path).map_err(|error| format!("cannot read `{}`: {error}", path.display()))?;
    (text.lines())
        .find_map(|line| line.strip_prefix("pub const OBSERVATION: u32 = ")?.strip_suffix(';'))
        .filter(|value| value.parse::<u32>().is_ok())
        .map(str::to_owned)
        .ok_or_else(|| format!("`{}` states no `OBSERVATION`", path.display()))
}

fn variable(name: &str) -> Result<String, String> {
    env::var(name).map_err(|error| format!("`{name}`: {error}"))
}

/// The `rust-lld` of the sysroot of `rustc`, a program of the host.
fn lld(rustc: &str) -> Result<PathBuf, String> {
    let printed = run(Command::new(rustc).args(["--print", "sysroot"]))?;
    let sysroot = String::from_utf8(printed).map_err(|_| format!("`{rustc}` printed no UTF-8 sysroot"))?;
    let host = variable("HOST")?;
    let lld = format!("rust-lld{}", env::consts::EXE_SUFFIX);
    Ok(Path::new(sysroot.trim_end())
        .join("lib/rustlib")
        .join(host)
        .join("bin")
        .join(lld))
}

/// Writes the stub `<file>.so` of the glibc library `soname` into `dir` with `lld`: each symbol of `symbols` at its
/// version, or at `GLIBC_2.17` on `aarch64`, the first glibc of AArch64. A stub holds no code. The link of the tracer
/// takes from it only the name, the version, and the library of each symbol.
fn stub(
    lld: &Path,
    dir: &Path,
    (soname, file): (&str, &str),
    symbols: &[(&str, &[&str])],
    aarch64: bool,
) -> Result<(), String> {
    let names = || symbols.iter().flat_map(|(_, names)| names.iter());
    let mut script: String = names().map(|name| format!("{name} = 0;\n")).collect();
    if symbols.iter().any(|(version, _)| !version.is_empty()) {
        script.push_str("VERSION {\n");
        if aarch64 {
            let all: Vec<&str> = names().copied().collect();
            writeln!(script, "GLIBC_2.17 {{ {}; }};", all.join("; ")).unwrap_or_default();
        } else {
            for (version, names) in symbols {
                writeln!(script, "{version} {{ {}; }};", names.join("; ")).unwrap_or_default();
            }
        }
        script.push_str("}\n");
    }
    let path = dir.join(format!("{file}.ld"));
    fs::write(&path, script).map_err(|error| format!("cannot write `{}`: {error}", path.display()))?;
    let emulation = if aarch64 { "aarch64linux" } else { "elf_x86_64" };
    let mut link = Command::new(lld);
    link.args(["-flavor", "gnu", "-shared", "-m", emulation, "-soname", soname, "-o"]);
    run(link.arg(dir.join(format!("{file}.so"))).arg(path)).map(drop)
}

/// Runs `command`. Gives its standard output, or its error output when it fails.
fn run(command: &mut Command) -> Result<Vec<u8>, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let ran = command
        .output()
        .map_err(|error| format!("cannot start `{program}`: {error}"))?;
    match ran.status.success() {
        true => Ok(ran.stdout),
        false => Err(format!("`{program}` failed:\n{}", String::from_utf8_lossy(&ran.stderr))),
    }
}
