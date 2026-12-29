//! The shared integration test fixtures.

pub(super) mod cargo;
pub(super) mod git;
pub(super) mod json;
pub(super) mod origin;
pub(super) mod pinned;
pub(super) mod reaped;
pub(super) mod scratch;
#[cfg(unix)]
pub(super) mod terminal;

/// `stderr` with no SR5029 warning. The load of the machine decides when a command waits long enough for admission to
/// warn, so a check of the exact text of a command removes the warning first.
pub(super) fn unwaited(stderr: &str) -> String {
    let mut waiting = false;
    let kept = stderr.split_inclusive('\n').filter(|line| {
        waiting = line.starts_with("warning[SR5029]: ") || (waiting && line.starts_with("  = "));
        !waiting
    });
    kept.collect()
}

/// The profile, work counts, and other details of a build result for people. An omitted count is zero.
pub(super) fn build_outcome(line: &str) -> Option<String> {
    let (operation, ended) = line.split_once(" passed ")?;
    let mut profile = match operation.trim_end() {
        "build" | "check" | "doc" | "run" => "dev",
        "test" => "test",
        "bench" => "bench",
        "fuzz" => "fuzz",
        _ => return None,
    };
    let detail = ended.trim_start().split_once("  ").map_or("", |(_, detail)| detail);
    let mut compiled = "0";
    let mut reused = "0";
    let mut other = String::new();
    for part in detail.split(" · ").filter(|part| !part.is_empty()) {
        match part.split_once(' ') {
            Some(("profile", name)) => profile = name,
            Some((n, "unit compiled" | "units compiled")) => compiled = n,
            Some((n, "unit reused" | "units reused")) => reused = n,
            _ => {
                other.push_str(" · ");
                other.push_str(part);
            }
        }
    }
    Some(format!(
        "profile={profile} · {compiled} compiled, {reused} reused{other}"
    ))
}

/// The triple of the host that runs the tests.
pub(super) fn host() -> String {
    let output = std::process::Command::new("rustc").arg("-vV").output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    text.lines()
        .find_map(|line| line.strip_prefix("host: "))
        .unwrap()
        .to_owned()
}

/// Makes a toolchain in `dir` that `sr` did not install. Its `rustc` starts the one of `sysroot`. The library of its
/// host and of each of `guests` is one empty file, because a host of the tests can lack the library of a guest. A
/// compile for a guest looks for its library in `dir`, or in the view of `sr` that holds a copy of its `rustc`, so its
/// crate takes no `core`. On Windows `sr` names the guest in an argument file. Gives the host.
pub(super) fn linked(dir: &std::path::Path, sysroot: &str, guests: &[&str]) -> String {
    let name = format!("bin/rustc{}", std::env::consts::EXE_SUFFIX);
    let compiler = std::path::Path::new(sysroot).join(&name);
    let host = host();
    let guests: Vec<&str> = guests.iter().copied().filter(|guest| *guest != host).collect();
    for target in guests.iter().chain([&&*host]) {
        let library = dir.join("lib/rustlib").join(target).join("lib");
        std::fs::create_dir_all(&library).unwrap();
        std::fs::write(library.join("libcore-none.rlib"), "").unwrap();
    }
    let program = format!(
        "fn main() {{\n    let guests: &[&str] = &{guests:?};\n    \
         let args: Vec<_> = std::env::args_os().skip(1).collect();\n    \
         let file = args.first().and_then(|arg| arg.to_str()?.strip_prefix('@'));\n    \
         let file = file.map_or(String::new(), |file| std::fs::read_to_string(file).unwrap());\n    \
         let mut rustc = std::process::Command::new({compiler:?});\n    \
         if args.iter().filter_map(|arg| arg.to_str()).chain(file.lines()).any(|arg| guests.contains(&arg)) {{\n        \
         rustc.arg(\"--sysroot\").arg(std::env::current_exe().unwrap().ancestors().nth(2).unwrap());\n    }}\n    \
         std::process::exit(rustc.args(args).status().unwrap().code().unwrap());\n}}\n"
    );
    std::fs::write(dir.join("rustc.rs"), program).unwrap();
    std::fs::create_dir(dir.join("bin")).unwrap();
    let mut rustc = std::process::Command::new(&compiler);
    rustc.current_dir(dir).args(["rustc.rs", "-o", &name]);
    assert!(rustc.status().unwrap().success());
    host
}

/// The test runner supplies the executable of this checkout, including when another checkout built the test.
pub(crate) fn executable() -> &'static str {
    static PROGRAM: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| std::env::var("CARGO_BIN_EXE_sr").unwrap());
    &PROGRAM
}

/// The name that a build script gets in `CARGO`. Keep the two dot components in the command.
pub(crate) fn as_cargo() -> String {
    let (dir, name) = executable().rsplit_once(std::path::is_separator).unwrap();
    format!("{dir}{sep}.{sep}.{sep}{name}", sep = std::path::MAIN_SEPARATOR)
}

/// `sr` in `dir`, with no variable but the admission root of the test ([`scratch::admission`]).
pub(super) fn sr(dir: impl AsRef<std::path::Path>) -> std::process::Command {
    let mut command = std::process::Command::new(executable());
    command
        .current_dir(dir)
        .env_clear()
        .envs([scratch::admission().unwrap()]);
    command
}
