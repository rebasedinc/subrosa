//! The reuse of the pass of a test case, and the trace that keys it.

use super::Scratch;
use super::age;
#[cfg(target_os = "linux")]
use super::bounded;
use super::json::Json;
use super::pinned;
use super::records;
use std::fs;
#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::Command;

/// The cases of the fixture of [`a_second_test_run_reuses_each_clean_pass_and_runs_each_changed_case`]: each of the
/// first six has a clean trace, and each other one does one thing that keeps its pass from reuse.
const REUSE_CASES: &str = r#"const VERSION: &str = "one";

#[test]
fn reads_input() {
    assert!(std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/input.txt")).unwrap().starts_with("ok"));
}

#[test]
fn reads_variable() {
    assert!(std::env::var_os("REUSE_VALUE").is_none_or(|value| !value.is_empty()));
}

#[test]
fn reads_declared() {
    assert!(std::env::var_os("DECLARED").is_some());
}

#[test]
fn sleeps() {
    std::thread::sleep(std::time::Duration::from_millis(1500));
}

#[test]
fn writes_temporary() {
    std::fs::write(std::env::temp_dir().join("version"), VERSION).unwrap();
}

#[test]
fn requests_entropy() {
    assert!(std::collections::HashMap::<u8, u8>::new().is_empty());
}

#[test]
fn reads_clock() {
    assert!(std::time::SystemTime::now() > std::time::UNIX_EPOCH);
}

#[cfg(unix)]
#[test]
fn reads_device() {
    use std::io::Read;
    let mut bytes = [0; 16];
    std::fs::File::open("/dev/urandom").unwrap().read_exact(&mut bytes).unwrap();
}

#[test]
fn opens_socket() {
    std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
}

#[test]
fn writes_outside() {
    std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/written.txt"), "x").unwrap();
}

#[test]
fn fails() {
    panic!("it fails");
}

#[test]
fn flaky() {
    let mark = std::env::temp_dir().join("attempt");
    if !mark.exists() {
        std::fs::write(&mark, "").unwrap();
        panic!("its first attempt fails");
    }
}

#[cfg(unix)]
#[test]
fn leaves_a_gap() {
    extern "C" fn each(_: *const std::ffi::c_char, _: *const std::ffi::c_void, _: i32) -> i32 {
        0
    }
    unsafe extern "C" {
        fn ftw(
            dir: *const std::ffi::c_char,
            each: extern "C" fn(*const std::ffi::c_char, *const std::ffi::c_void, i32) -> i32,
            open: i32,
        ) -> i32;
    }
    // SAFETY: the directory is a C string, and the callback reads nothing.
    assert_eq!(unsafe { ftw(c".".as_ptr(), each, 1) }, 0);
}
"#;

/// The reuse of a test case. A second `sr test` with no change starts no process for a
/// case whose clean pass the store holds, and reports it as reused, from this machine. A change of the content that a
/// case read runs that case again. A case can enumerate its environment with no read of a name, so a change of one
/// variable that its process gets, as one of the host or of the root `[env]`, runs each case again. So does a change
/// of its runner, of its binary, or of its toolchain. A case that wrote outside its private directory, opened a
/// socket, left a gap, failed, read the realtime clock, read a device of entropy, or has a flaky history always
/// runs. A `HashMap` takes its seed from the
/// entropy that the tracer serves, so its pass is reused. A line of the history with another outcome for the key of a
/// pass marks the case flaky while that key stays. A new binary or runner records fresh passes.
/// Catches missing inputs, a pass from an incomplete trace, and a flaky mark that a pass clears.
/// Oracle: the fixture, whose cases do each effect by hand, and the warning `slow` (SR5025), which only a case that
/// runs can give.
#[test]
fn a_second_test_run_reuses_each_clean_pass_and_runs_each_changed_case() {
    let scratch = Scratch::new("test-reuse");
    let root = format!(
        "[workspace]\nmembers = [\"util\", \"wrap\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    let manifest = |declared: &str, rest: &str| {
        let text = format!("{root}\n[env]\nDECLARED = \"{declared}\"\n\n[test]\nretries = 1\n{rest}");
        scratch.write("subrosa.toml", &text);
    };
    manifest("one", "");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.util]\nkind = \"lib\"\ntest = false\ndoctest = false\n\n\
         [crates.cases]\nkind = \"test\"\npath = \"cases.rs\"\n",
    );
    scratch.write("util/cases.rs", REUSE_CASES);
    scratch.write("util/input.txt", "ok one\n");
    // The runner starts the program of its arguments after the first, and exits as that program exits.
    let wrap = "fn main() {\n    let args: Vec<_> = std::env::args_os().skip(2).collect();\n    \
                let status = std::process::Command::new(&args[0]).args(&args[1..]).status().unwrap();\n    \
                std::process::exit(status.code().unwrap_or(1));\n}\n";
    scratch.write("wrap/src/main.rs", wrap);
    scratch.write(
        "wrap/subrosa.toml",
        "[package]\nname = \"wrap\"\n\n[crates.wrap]\nkind = \"bin\"\ntest = false\n",
    );
    let clean = [
        "reads_declared",
        "reads_input",
        "reads_variable",
        "requests_entropy",
        "sleeps",
        "writes_temporary",
    ];
    let but = |left: &[&str]| -> Vec<String> {
        (clean.iter().filter(|name| !left.contains(name)))
            .map(|name| (*name).to_owned())
            .collect()
    };
    // The cases of a run that the store reused, by name, sorted. `fails` fails each run.
    let run = |set: &[&str], value: Option<&str>| {
        let mut command = scratch.command(&[&["--format", "json"][..], set, &["test", "-p", "util"]].concat());
        if let Some(value) = value {
            command.env("REUSE_VALUE", value);
        }
        let output = command.output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stdout}\n{stderr}");
        let mut reused: Vec<String> = (records(&stdout, "case").into_iter().map(Json::parse))
            .filter(|case| *case.get("reused") != Json::Null)
            .map(|case| {
                assert_eq!(case.get("reused").get("origin").text(), "this machine", "{stdout}");
                case.get("name").text().to_owned()
            })
            .collect();
        reused.sort();
        (reused, stdout)
    };
    let reused = |set: &[&str], value: Option<&str>| run(set, value).0;
    // The first run records each clean pass.
    assert_eq!(reused(&[], None), but(&clean));
    // With no change, no clean case starts a process: `sleeps` runs past `slow` when it runs.
    manifest("one", "slow = 1\n");
    let (shown, stdout) = run(&[], None);
    assert_eq!(shown, but(&[]), "{stdout}");
    assert!(!stdout.contains(r#""code":"SR5025""#), "{stdout}");
    // A file that one case read runs that case alone.
    scratch.write("util/input.txt", "ok two\n");
    assert_eq!(reused(&[], None), but(&["reads_input"]));
    // A case keys each variable that it reads, and its whole environment after a whole read, which no hook sees on
    // Linux. A new variable of the host, then a new entry of the root `[env]`, runs again the case that reads it, there
    // each case, with a trace, and the next run reuses each pass.
    let changed = |reader| match cfg!(target_os = "linux") {
        true => but(&clean),
        false => but(&[reader]),
    };
    assert_eq!(reused(&[], Some("set")), changed("reads_variable"));
    assert_eq!(reused(&[], Some("set")), but(&[]));
    manifest("two", "slow = 1\n");
    assert_eq!(reused(&[], Some("set")), changed("reads_declared"));
    assert_eq!(reused(&[], Some("set")), but(&[]));
    // A changed binary records fresh passes.
    scratch.write("util/cases.rs", &REUSE_CASES.replace("\"one\"", "\"two\""));
    assert_eq!(reused(&[], Some("set")), but(&clean));
    assert_eq!(reused(&[], Some("set")), but(&[]));
    // A line of the history that failed with the key of the pass of `reads_input`, as a run beside this one leaves it.
    // The note holds its key, its payload, then the BLAKE3 of both. A case of the payload starts 62 bytes before its
    // name with its outcome (0 passed, 1 failed), then its flags, whose bit 0 marks it flaky.
    let named = [&11_u32.to_le_bytes()[..], b"reads_input"].concat();
    let (note, at) = (fs::read_dir(scratch.0.join("store/history-v4")).unwrap().flatten())
        .find_map(|entry| {
            let at = fs::read(entry.path())
                .unwrap()
                .windows(15)
                .position(|bytes| bytes == named)?;
            Some((entry.path(), at - 58))
        })
        .unwrap();
    let mut forged = fs::read(&note).unwrap();
    forged.truncate(forged.len() - 32);
    assert_eq!((forged[at], forged[at + 1] & 1), (0, 0), "a pass with no flaky mark");
    forged[at] = 1;
    forged.extend_from_slice(subrosa::digest::B3::of(&forged).as_bytes());
    fs::write(&note, forged).unwrap();
    // Its next pass has two outcomes for one key, so it runs while that key stays. A new key starts with no mark.
    assert_eq!(reused(&[], Some("set")), but(&["reads_input"]));
    assert_eq!(reused(&[], Some("set")), but(&["reads_input"]));
    scratch.write("util/input.txt", "ok three\n");
    assert_eq!(reused(&[], Some("set")), but(&["reads_input"]));
    assert_eq!(reused(&[], Some("set")), but(&[]));
    // A local toolchain whose `rustc` runs the pinned one has another identity. Its shell makes each compile impure on
    // macOS, so each run links the binary again, and the test checks no later reuse of it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bare = scratch.0.join("bare");
        scratch.write(
            "bare/bin/rustc",
            &format!("#!/bin/sh\nexec '{}/bin/rustc' \"$@\"\n", pinned::sysroot()),
        );
        fs::create_dir_all(bare.join("lib/rustlib")).unwrap();
        fs::set_permissions(bare.join("bin/rustc"), fs::Permissions::from_mode(0o755)).unwrap();
        let key = format!("toolchains.{}={}", pinned::channel(), bare.display());
        assert_eq!(reused(&["--set", &key], Some("set")), but(&clean));
    }
    // A case that a runner starts keys the identity and the arguments of the runner.
    assert_eq!(scratch.sr(&["build", "-p", "wrap"]).status.code(), Some(0));
    let runner = |mark: &str| {
        let program = format!("target/debug/wrap{}", std::env::consts::EXE_SUFFIX);
        let entry = format!("slow = 1\n\n[target.\"cfg(all())\"]\nrunner = [\"{program}\", \"{mark}\"]\n");
        manifest("two", &entry);
    };
    runner("a");
    assert_eq!(reused(&[], Some("set")), but(&clean));
    assert_eq!(reused(&[], Some("set")), but(&[]));
    runner("b");
    assert_eq!(reused(&[], Some("set")), but(&clean));
}

/// The seed of a test run. Each traced run of a case gets a new seed, and the command that SR5077 gives for its
/// failure names it. An explicit seed applies on the first run too.
/// `sr test --failed` gives a failed case the seed of its last run. The case prints the hash of a `HashMap` seed, which
/// the entropy that the tracer serves gives. Catches a seed that does not reach the tracer, a printed seed that is not
/// the seed of the run, a `--failed` that drops the recorded seed, and a seed that does not change between runs. Oracle:
/// the output of the first run with each seed. Two seeds give one hash with a probability of 2^-64. A traced failure
/// keeps the trace on for its binary, so a later run of a binary that only fails prints a seed too.
#[test]
fn a_failed_test_names_its_seed_and_the_seed_repeats_its_entropy() {
    let scratch = Scratch::new("test-seed");
    let root = format!(
        "[workspace]\nmembers = [\"util\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.util]\nkind = \"lib\"\ntest = false\ndoctest = false\n\n\
         [crates.cases]\nkind = \"test\"\npath = \"cases.rs\"\n",
    );
    let case = "#[test]\nfn hashes() {\n    use std::hash::BuildHasher;\n    \
                let hash = std::collections::hash_map::RandomState::new().hash_one(0u8);\n    \
                std::panic::panic_any(String::from(\"hash \") + &hash.to_string());\n}\n";
    scratch.write("util/cases.rs", case);
    // The seed of the command that SR5077 gives, and the hash that the case printed.
    let run = |words: &[&str]| -> (String, String) {
        let output = scratch.sr(&[&["test", "-p", "util"], words].concat());
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(1), "{words:?}: {stderr}");
        let after = |mark: &str| -> String {
            let (_, after) = stderr.split_once(mark).unwrap_or_else(|| panic!("{mark}: {stderr}"));
            after.chars().take_while(char::is_ascii_hexdigit).collect()
        };
        (after("test:hashes --seed "), after("hash "))
    };
    let first = run(&["--seed", "2a"]);
    assert_eq!(first.0, "000000000000002a");
    let second = run(&[]);
    assert_ne!(second.0, first.0);
    assert_ne!(second.1, first.1);
    assert_eq!(run(&["--seed", &second.0]), second);
    assert_eq!(run(&["--failed"]), second);
    assert_eq!(run(&["--seed", "2a"]), first);
}

/// The case of [`a_traced_case_that_runs_subrosa_gives_its_build_the_trace_of_that_subrosa`]: it runs a copy of
/// subrosa in its private temporary directory, so the program of the nested subrosa is not that of its caller, as
/// under the `sr test` of the gate. In each store of `STORES`, it builds a project with a build script there twice. In
/// the store of its caller, the nested subrosa takes the tracer library of its caller. In a store of its own, it takes
/// another library. The script and the library name the process of the case, so each run compiles them again. The
/// second build reuses the two compiles and the run of the script of the first, which a run reuses only with a trace
/// that is complete.
const NESTED_CASE: &str = r#"
#[test]
fn nested() {
    let sr = std::env::temp_dir().join(std::path::Path::new(SR).file_name().unwrap());
    std::fs::copy(SR, &sr).unwrap();
    for (at, store) in STORES.iter().enumerate() {
        let dir = std::env::temp_dir().join(format!("inner-{at}"));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("subrosa.toml"), MANIFEST).unwrap();
        let script = format!("fn main() {{\n    println!(\"cargo::rustc-env=RUN={}\");\n}}\n", std::process::id());
        std::fs::write(dir.join("build.rs"), script).unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub const RUN: &str = env!(\"RUN\");\n").unwrap();
        let build = || {
            let built = std::process::Command::new(&sr)
                .args(["--set", &format!("store={store}")])
                .args(ARGS)
                .arg("build")
                .current_dir(&dir)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&built.stderr).into_owned();
            assert!(built.status.success(), "{store}: {stderr}");
            stderr
        };
        let first = build();
        assert!(first.ends_with("  3 units compiled\n"), "{store}: {first}");
        let again = build();
        assert!(again.ends_with("  3 units reused\n"), "{store}: {again}");
    }
}
"#;

/// A case that runs a nested subrosa. Under the trace of `sr test`, the tracer of the case
/// does not enter a process that starts under the trace of the nested subrosa. So that subrosa traces its build as it
/// does alone, with the same store and so the same tracer library, and with a store and a library of its own. The case
/// passes in each run, and no run reuses it: it writes the store `inner-store`, outside its temporary directory. Catches a
/// tracer that gives such a process its own trace, or
/// takes its library out of it, and a Windows tracer that enters it beside the tracer of the nested subrosa: the nested
/// build finds no record of its build script or its link, and runs them again. Oracle: the second nested build of a run reuses each
/// action only when the first one traced it. The first run of the test traces the case.
#[test]
fn a_traced_case_that_runs_subrosa_gives_its_build_the_trace_of_that_subrosa() {
    let scratch = Scratch::new("test-nested-trace");
    let pin = pinned::channel();
    scratch.root(&["util"], "\n[test]\ntimeout = 120\n");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.util]\nkind = \"lib\"\ntest = false\ndoctest = false\n\n\
         [crates.cases]\nkind = \"test\"\npath = \"cases.rs\"\n",
    );
    let stores = ["store", "inner-store"].map(|store| scratch.0.join(store).display().to_string());
    let mut args = Vec::new();
    for (key, value) in pinned::keys(pin, pinned::sysroot()) {
        args.extend(["--set".to_owned(), format!("{key}={value}")]);
    }
    let manifest = format!("[package]\nname = \"inner\"\n\n[toolchain]\nchannel = \"{pin}\"\n");
    let sr = env!("CARGO_BIN_EXE_sr");
    scratch.write(
        "util/cases.rs",
        &format!(
            "const SR: &str = {sr:?};\nconst STORES: &[&str] = &{stores:?};\nconst ARGS: &[&str] = &{args:?};\n\
             const MANIFEST: &str = {manifest:?};\n{NESTED_CASE}"
        ),
    );
    for _ in 0..2 {
        let ran = scratch.sr(&["--format", "json", "test", "-p", "util"]);
        let stdout = String::from_utf8(ran.stdout).unwrap();
        let cases: Vec<(String, bool)> = (records(&stdout, "case").into_iter().map(Json::parse))
            .map(|case| (case.get("outcome").text().to_owned(), *case.get("reused") != Json::Null))
            .collect();
        assert_eq!(
            (ran.status.code(), cases),
            (Some(0), vec![("passed".to_owned(), false)]),
            "{stdout}"
        );
    }
}

/// The case of [`a_case_that_runs_a_nested_build_stands_for_its_run`]: it builds a package with a build script in its
/// temporary directory through a nested subrosa, whose store is there too.
const NESTED_BUILD_CASE: &str = r#"
#[test]
fn nested() {
    let dir = std::env::temp_dir().join("inner");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("subrosa.toml"), MANIFEST).unwrap();
    std::fs::write(dir.join("build.rs"), "fn main() {\n    println!(\"cargo::rustc-env=RUN=one\");\n}\n").unwrap();
    std::fs::write(dir.join("src/lib.rs"), "pub const RUN: &str = env!(\"RUN\");\n").unwrap();
    let store = std::env::temp_dir().join("store");
    let built = std::process::Command::new(SR)
        .arg("--set")
        .arg(format!("store={}", store.display()))
        .args(ARGS)
        .arg("build")
        .current_dir(&dir)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success() && stderr.ends_with("  3 units compiled\n"), "{stderr}");
}
"#;

/// Contract (the promise of v0.1 "No slower in a daily workflow"): a run of `sr test` with no change
/// starts no process for a case that starts `sr`. The nested subrosa traces its build under a trace of its own, then
/// gives the tracer of the case what each of its runs did (`sr_observe`), which closes the gap of each run. Its
/// detached helpers, such as its admission custody, leave the run of the case. Catches a gap that no nested subrosa
/// closes, a helper that outlives the case inside its trace, and a nested build whose observations the case misses.
/// The first run traces the case. The second reuses its clean pass and reports its origin.
#[test]
fn a_case_that_runs_a_nested_build_stands_for_its_run() {
    let pin = pinned::channel();
    let mut args = Vec::new();
    for (key, value) in pinned::keys(pin, pinned::sysroot()) {
        args.extend(["--set".to_owned(), format!("{key}={value}")]);
    }
    let manifest = format!("[package]\nname = \"inner\"\n\n[toolchain]\nchannel = \"{pin}\"\n");
    let sr = env!("CARGO_BIN_EXE_sr");
    let cases = format!(
        "const SR: &str = {sr:?};\nconst ARGS: &[&str] = &{args:?};\nconst MANIFEST: &str = {manifest:?};\n{NESTED_BUILD_CASE}"
    );
    let scratch = reuse_cases("test-nested-reuse", &cases);
    age(&scratch.0);
    for reused in [false, true] {
        let ran = scratch.sr(&["--format", "json", "test", "-p", "util"]);
        let stdout = String::from_utf8(ran.stdout).unwrap();
        let cases: Vec<(String, bool)> = (records(&stdout, "case").into_iter().map(Json::parse))
            .map(|case| (case.get("outcome").text().to_owned(), *case.get("reused") != Json::Null))
            .collect();
        assert_eq!(
            (ran.status.code(), cases),
            (Some(0), vec![("passed".to_owned(), reused)]),
            "{stdout}"
        );
    }
}

/// A test can read each argument of its process. A pass for other arguments must not hide its failure.
/// The fixture cases fail only when `--show-output` reaches them. The cached pass cannot satisfy that
/// invocation.
#[test]
fn a_test_pass_keys_each_harness_argument() {
    let check = r#"assert!(!std::env::args_os().any(|arg| arg == "--show-output"));"#;
    let scratch = reuse_cases("test-argv", &format!("#[test]\nfn sees_args() {{ {check} }}\n"));
    let manifest = fs::read_to_string(scratch.0.join("util/subrosa.toml")).unwrap();
    scratch.write(
        "util/subrosa.toml",
        &(manifest + "\n[crates.custom]\nkind = \"test\"\npath = \"custom.rs\"\nharness = false\n"),
    );
    scratch.write("util/custom.rs", &format!("fn main() {{ {check} }}\n"));
    age(&scratch.0);
    let base = ["--format", "json", "test", "-p", "util"];
    for reused in [false, true] {
        let ran = scratch.sr(&base);
        let stdout = String::from_utf8(ran.stdout).unwrap();
        assert_eq!(ran.status.code(), Some(0), "{stdout}");
        assert_eq!(
            super::case_outcomes(&stdout),
            ["cases sees_args passed", "custom custom passed"]
        );
        for case in records(&stdout, "case").into_iter().map(Json::parse) {
            assert_eq!(*case.get("reused") != Json::Null, reused, "{stdout}");
        }
    }
    let ran = scratch.sr(&[&base[..], &["--", "--show-output"]].concat());
    let stdout = String::from_utf8(ran.stdout).unwrap();
    assert_eq!(ran.status.code(), Some(1), "{stdout}");
    assert_eq!(
        super::case_outcomes(&stdout),
        ["cases sees_args failed", "custom custom failed"]
    );
}

/// A quiet libtest run reports each selected case. A missing named line must not hide a failure.
/// The fixture declares a passing, failing, ignored, and filtered case. Their names and outcomes determine the
/// report.
#[test]
fn quiet_libtest_reports_each_case_outcome() {
    let cases = "#[test]\nfn fails() { panic!() }\n#[test]\nfn passes() {}\n\
                 #[test]\n#[ignore]\nfn ignored() {}\n#[test]\nfn skipped() { panic!() }\n";
    let scratch = reuse_cases("test-quiet", cases);
    let ran = scratch.sr(&[
        "--format", "json", "test", "-p", "util", "--", "--quiet", "--skip", "skipped",
    ]);
    let stdout = String::from_utf8(ran.stdout).unwrap();
    assert_eq!(ran.status.code(), Some(1), "{stdout}");
    assert_eq!(
        super::case_outcomes(&stdout),
        [
            "cases fails failed",
            "cases ignored ignored",
            "cases passes passed",
            "cases skipped filtered"
        ],
        "{stdout}"
    );
}

/// The library of [`a_run_of_one_process_stands_for_its_run`]: a doctest that must not compile, and a doctest that
/// rustdoc ignores. rustdoc compiles the first in a `rustc`, which links nothing.
const UNIT_LIBRARY: &str = "//! A library.\n\n/// ```compile_fail\n/// let x: u32 = \"one\";\n/// ```\n///\n\
                            /// ```ignore\n/// not rust\n/// ```\npub fn one() -> u32 {\n    1\n}\n";

/// The custom harness of [`a_run_of_one_process_stands_for_its_run`]: it reads `input.txt`, runs longer than a `slow`
/// of 1 s, and fails when its input starts with `fail`.
const UNIT_HARNESS: &str = "fn main() {\n    let input = std::fs::read_to_string(\"input.txt\").unwrap();\n    \
                            std::thread::sleep(std::time::Duration::from_millis(1100));\n    \
                            assert!(!input.starts_with(\"fail\"), \"{input}\");\n}\n";

/// Contract (the promise of v0.1 "a test run with no change starts no process for a test whose inputs did
/// not change"): the process tree of a run of one process is one unit of reuse, with zero or more cases. The second
/// `sr test` with no change starts no process for the doctests of a library, for a library with no doctest, or for a
/// custom harness. Each passed case shows as reused from this machine, and an ignored doctest stays ignored. A change
/// of the input of the harness runs the harness again, and the doctests stay reused. A failure of the harness names its
/// seed, and `--failed` gives it that seed again. SR5077 gives the command with the seed for the failed harness. Catches
/// a run of one process that takes no trace, a tree that a run reuses on its first key alone, a library with no
/// doctest that starts `rustdoc --test` on each run (task 06), a reused ignored doctest, a failure that loses its seed,
/// and an SR5077 that names no seed of a run of one process. The first run records a clean pass.
/// The next run reuses it. The trace counts each rustdoc process. The warning `slow` (SR5025) shows that the
/// harness ran, because only a harness that runs can give it. The seed `5eed` has 16 hex digits in SR5077.
#[test]
fn a_run_of_one_process_stands_for_its_run() {
    let scratch = Scratch::new("test-unit-reuse");
    let root = format!(
        "[workspace]\nmembers = [\"util\", \"bare\"]\n\n[toolchain]\nchannel = \"{}\"\n\n[test]\nslow = 1\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.util]\nkind = \"lib\"\ntest = false\n\n\
         [crates.custom]\nkind = \"test\"\npath = \"custom.rs\"\nharness = false\n",
    );
    scratch.write("util/src/lib.rs", UNIT_LIBRARY);
    scratch.write("util/custom.rs", UNIT_HARNESS);
    scratch.write("util/input.txt", "one\n");
    scratch.write(
        "bare/subrosa.toml",
        "[package]\nname = \"bare\"\n\n[crates.bare]\nkind = \"lib\"\ntest = false\n",
    );
    scratch.write(
        "bare/src/lib.rs",
        "//! A library with no doctest.\n\npub fn two() -> u32 {\n    2\n}\n",
    );
    age(&scratch.0);
    let trace = scratch.0.with_extension("trace.json");
    // The count of `rustdoc` processes in the trace of the last run.
    let rustdoc = || {
        (fs::read_to_string(&trace).unwrap().lines())
            .filter(|line| line.contains(r#""cat":"process""#) && line.contains(r#"{"name":"rustdoc"#))
            .count()
    };
    // The exit code, each case as `<name> <outcome>`, then `reused` for a reused pass, the seed of the harness, and
    // whether the harness ran past `slow`.
    let run = |words: &[&str]| -> (Option<i32>, Vec<String>, Option<String>, bool) {
        let args = [
            "--trace",
            trace.to_str().unwrap(),
            "--format",
            "json",
            "test",
            "-p",
            "util",
            "-p",
            "bare",
        ];
        let output = scratch.sr(&[&args[..], words].concat());
        let stdout = String::from_utf8(output.stdout).unwrap();
        let mut seed = None;
        let mut cases: Vec<String> = (records(&stdout, "case").into_iter().map(Json::parse))
            .map(|case| {
                if case.get("crate").text() == "custom" && *case.get("seed") != Json::Null {
                    seed = Some(case.get("seed").text().to_owned());
                }
                let mut line = format!("{} {}", case.get("name").text(), case.get("outcome").text());
                if *case.get("reused") != Json::Null {
                    assert_eq!(case.get("reused").get("origin").text(), "this machine", "{stdout}");
                    line.push_str(" reused");
                }
                line
            })
            .collect();
        cases.sort();
        let slow = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .any(|record| record.get("code").text() == "SR5025");
        (output.status.code(), cases, seed, slow)
    };
    let cases = |custom: &str, doctests: &str| -> Vec<String> {
        vec![
            format!("custom {custom}"),
            format!("util/src/lib.rs - one (line 3) - compile fail passed{doctests}")
                .replace('/', std::path::MAIN_SEPARATOR_STR),
            "util/src/lib.rs - one (line 7) ignored".replace('/', std::path::MAIN_SEPARATOR_STR),
        ]
    };
    // The first run records the custom harness and the doctests of both libraries.
    let (code, ran, seed, slow) = run(&[]);
    assert_eq!(
        (code, ran, seed.is_some(), slow, rustdoc()),
        (Some(0), cases("passed", ""), true, true, 2)
    );
    // With no change, no tree starts a process, also the doctests of `bare`, which has none.
    let (code, ran, _, slow) = run(&[]);
    assert_eq!(
        (code, ran, slow, rustdoc()),
        (Some(0), cases("passed reused", " reused"), false, 0)
    );
    // A change of the input of the harness runs it again. The doctests read no such input.
    scratch.write("util/input.txt", "two\n");
    let (code, ran, _, slow) = run(&[]);
    assert_eq!(
        (code, ran, slow, rustdoc()),
        (Some(0), cases("passed", " reused"), true, 0)
    );
    let (code, ran, _, slow) = run(&[]);
    assert_eq!((code, ran, slow), (Some(0), cases("passed reused", " reused"), false));
    // A failure names the seed of its traced run, and `--failed` gives the harness that seed again.
    scratch.write("util/input.txt", "fail\n");
    let (code, ran, failed, _) = run(&[]);
    assert_eq!((code, ran), (Some(1), cases("failed", " reused")));
    let (code, _, again, _) = run(&["--failed"]);
    assert_eq!((code, again.is_some(), again), (Some(1), true, failed));
    let output = scratch.sr(&["--format", "json", "test", "-p", "util", "--seed", "5eed"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let records: Vec<Json> = records(&stdout, "diagnostic").into_iter().map(Json::parse).collect();
    let failed: Vec<(&str, Vec<&str>)> = (records.iter())
        .filter(|record| record.get("code").text() == "SR5077")
        .map(|record| (record.get("message").text(), record.get("help").texts()))
        .collect();
    let named = (
        "`custom` of the test `custom` of `util` failed: exit 101",
        vec!["run it again with `sr test -p util crate:custom --seed 0000000000005eed`"],
    );
    assert_eq!((output.status.code(), failed), (Some(1), vec![named]), "{stdout}");
}

/// An unchanged linked doctest reuses its pass once its trace covers every input.
/// The first run records the linker. The next run starts no test process.
/// Catches temporary binaries used as inputs, ELF linkers that read entropy, and PE timestamps that depend on the clock.
#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", target_env = "gnu"),
    target_env = "msvc"
))]
#[test]
fn an_unchanged_linked_doctest_reuses_its_traced_pass() {
    let scratch = Scratch::new("doctest-reuse");
    let root = format!(
        "[workspace]\nmembers = [\"util\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.util]\nkind = \"lib\"\ntest = false\n",
    );
    scratch.write(
        "util/src/lib.rs",
        "/// ```\n/// assert_eq!(util::one(), 1);\n/// ```\npub fn one() -> u32 {\n    1\n}\n",
    );
    age(&scratch.0);
    // The exit code, and each case as `<name> <outcome>`, then `reused` for a pass from this machine.
    let run = || -> (Option<i32>, Vec<String>) {
        let output = scratch.sr(&["--format", "json", "test", "-p", "util"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let cases = (records(&stdout, "case").into_iter().map(Json::parse))
            .map(|case| {
                let mut line = format!("{} {}", case.get("name").text(), case.get("outcome").text());
                if *case.get("reused") != Json::Null {
                    assert_eq!(case.get("reused").get("origin").text(), "this machine", "{stdout}");
                    line.push_str(" reused");
                }
                line
            })
            .collect();
        (output.status.code(), cases)
    };
    let source = std::path::PathBuf::from("util").join("src").join("lib.rs");
    let case = |reused: &str| vec![format!("{} - one (line 1) passed{reused}", source.display())];
    assert_eq!(run(), (Some(0), case("")));
    assert_eq!(run(), (Some(0), case(" reused")));
}

/// The cases of [`a_case_that_serves_and_connects_inside_its_tree_is_reused`]. Each serves on a socket of loopback or of
/// Unix, and connects to it from its own process.
const SERVED: &str = r#"use std::io::{Read, Write};

#[test]
fn tcp() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (mut server, _) = listener.accept().unwrap();
    client.write_all(b"x").unwrap();
    let mut byte = [0];
    server.read_exact(&mut byte).unwrap();
}

#[test]
fn udp() {
    let a = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let b = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    a.connect(b.local_addr().unwrap()).unwrap();
    b.connect(a.local_addr().unwrap()).unwrap();
    a.send(b"x").unwrap();
    assert_eq!(b.recv(&mut [0]).unwrap(), 1);
}

#[cfg(unix)]
#[test]
fn unix() {
    let path = std::env::temp_dir().join("served");
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let mut client = std::os::unix::net::UnixStream::connect(&path).unwrap();
    let (mut server, _) = listener.accept().unwrap();
    client.write_all(b"x").unwrap();
    let mut byte = [0];
    server.read_exact(&mut byte).unwrap();
    std::fs::remove_file(&path).unwrap();
}
"#;

/// The reuse of each pass of `cases`, by the name of each case, in two runs of `sr test`, with the variables
/// `env`.
fn reuses(scratch: &Scratch, env: &[(&str, &str)]) -> Vec<Vec<(String, bool)>> {
    (0..2)
        .map(|_| {
            let mut command = scratch.command(&["--format", "json", "test", "-p", "util"]);
            command.envs(env.iter().copied());
            let ran = command.output().unwrap();
            let stdout = String::from_utf8(ran.stdout).unwrap();
            assert_eq!(ran.status.code(), Some(0), "{stdout}");
            let mut cases: Vec<(String, bool)> = (records(&stdout, "case").into_iter().map(Json::parse))
                .map(|case| {
                    assert_eq!(case.get("outcome").text(), "passed", "{stdout}");
                    (case.get("name").text().to_owned(), *case.get("reused") != Json::Null)
                })
                .collect();
            cases.sort();
            cases
        })
        .collect()
}

/// Contract: the whole environment of a case keys no variable that subrosa sets for each process. On Windows, the
/// supervisor of a subrosa gives each command that it starts another endpoint of the PDB server
/// (`_MSPDBSRV_ENDPOINT_`), and a case of that command never sees the value. Catches the key that held it: under a
/// parent subrosa, such as the lab, no run reused the pass of a case that reads its whole environment (`semver warm
/// test` on Windows, 1.111 s against 0.674 s for Cargo, 2026-12-08). Oracle: the contract of reuse. The case reads
/// each variable, and the second pair of runs has another endpoint, so each of its runs reuses the pass.
#[cfg(windows)]
#[test]
fn a_case_keys_no_endpoint_that_its_parent_gave_subrosa() {
    let case = "#[test]\nfn reads_each_variable() {\n    assert!(std::env::vars_os().count() > 0);\n}\n";
    let scratch = reuse_cases("test-endpoint", case);
    age(&scratch.0);
    let run = |reused: bool| vec![("reads_each_variable".to_owned(), reused)];
    let first = reuses(&scratch, &[("_MSPDBSRV_ENDPOINT_", "one")]);
    assert_eq!(first, [run(false), run(true)]);
    let second = reuses(&scratch, &[("_MSPDBSRV_ENDPOINT_", "two")]);
    assert_eq!(second, [run(true), run(true)]);
}

/// Contract: a socket that stays inside the tree of a case keeps its pass reusable. A TCP connection whose
/// two ends are in the trace, a pair of connected UDP sockets, and a Unix stream socket whose peer is the process of the
/// case each stay inside. Catches a socket of loopback taken as one that reaches past the tree, which runs each such
/// case again on each run. The first run traces each case. The next reuses each clean pass.
#[test]
fn a_case_that_serves_and_connects_inside_its_tree_is_reused() {
    let scratch = reuse_cases("test-served", SERVED);
    age(&scratch.0);
    let cases: &[&str] = if cfg!(unix) {
        &["tcp", "udp", "unix"]
    } else {
        &["tcp", "udp"]
    };
    let run = |reused: bool| {
        cases
            .iter()
            .map(|name| ((*name).to_owned(), reused))
            .collect::<Vec<_>>()
    };
    assert_eq!(reuses(&scratch, &[]), [run(false), run(true)]);
}

/// The cases of [`a_case_whose_socket_reaches_past_its_tree_is_never_reused`]. `connects` connects to the listener of the
/// port `OUTSIDE_PORT`, and `sends` sends a datagram to the Unix socket of the path `OUTSIDE_PATH`, with no connect.
const REACHES: &str = r#"#[test]
fn connects() {
    let port: u16 = std::env::var("OUTSIDE_PORT").unwrap().parse().unwrap();
    std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
}

#[cfg(unix)]
#[test]
fn sends() {
    let socket = std::os::unix::net::UnixDatagram::unbound().unwrap();
    socket.send_to(b"x", std::env::var("OUTSIDE_PATH").unwrap()).unwrap();
}
"#;

/// Contract: a socket whose peer is outside the tree of a case keeps the case from reuse, also a send of a Unix
/// datagram to a path with no connect. Catches the main risk of the reuse of sockets: a pass that depends on a process
/// outside the tree, which a later run reuses while that process changes. Oracle: the rules of reuse, by hand, with
/// each peer outside the tree: a listener of this test, which accepts nothing, and a Unix datagram socket of this test.
#[test]
fn a_case_whose_socket_reaches_past_its_tree_is_never_reused() {
    let scratch = reuse_cases("test-reaches", REACHES);
    age(&scratch.0);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let path = scratch.0.join("outside");
    #[cfg(unix)]
    let _receiver = std::os::unix::net::UnixDatagram::bind(&path).unwrap();
    let path = path.to_str().unwrap();
    let cases: &[&str] = if cfg!(unix) {
        &["connects", "sends"]
    } else {
        &["connects"]
    };
    let never: Vec<_> = cases.iter().map(|name| ((*name).to_owned(), false)).collect();
    let env = [("OUTSIDE_PORT", port.as_str()), ("OUTSIDE_PATH", path)];
    assert_eq!(reuses(&scratch, &env), [never.clone(), never]);
}

/// The verification of reuse, on each host where a test can reach a server through calls of the kernel that no hook of
/// the tracer sees ([`verification::UNSEEN`]).
#[cfg(any(
    all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod verification {
    use super::{Json, Scratch, records, reuse_cases};
    use std::fs;

    /// The source of the fixtures of the verification of reuse before their cases: `answer()` asks the server of the port
    /// `ANSWER_PORT` for one byte through calls of the kernel that no hook of the tracer sees. It reads `ROUND`, so a new
    /// value gives each case a new key.
    const UNSEEN: &str = r#"#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const CALLS: [usize; 4] = [41, 42, 0, 3];
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const CALLS: [usize; 4] = [198, 203, 63, 57];
#[cfg(target_os = "macos")]
const CALLS: [usize; 4] = [97, 98, 3, 6];

/// The call `number` of the kernel with three arguments, with no function of the C library.
unsafe fn call(number: usize, [a, b, c]: [usize; 3]) -> isize {
    let result: isize;
    // SAFETY: the caller gives the arguments of the call.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    unsafe {
        std::arch::asm!("syscall", inlateout("rax") number as isize => result, in("rdi") a, in("rsi") b, in("rdx") c,
            lateout("rcx") _, lateout("r11") _, options(nostack));
    }
    // SAFETY: the caller gives the arguments of the call.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    unsafe {
        std::arch::asm!("svc 0", in("x8") number, inlateout("x0") a as isize => result, in("x1") b, in("x2") c,
            options(nostack));
    }
    // SAFETY: the caller gives the arguments of the call.
    #[cfg(target_os = "macos")]
    unsafe {
        std::arch::asm!("svc 0x80", in("x16") number, inlateout("x0") a as isize => result, inlateout("x1") b => _,
            in("x2") c, options(nostack));
    }
    result
}

fn answer() -> [u8; 1] {
    assert!(std::env::var_os("ROUND").is_some());
    let port: u16 = std::env::var("ANSWER_PORT").unwrap().parse().unwrap();
    let mut address = [0_u8; 16];
    address[..2].copy_from_slice(if cfg!(target_os = "macos") { &[16, 2] } else { &[2, 0] });
    address[2..4].copy_from_slice(&port.to_be_bytes());
    address[4..8].copy_from_slice(&[127, 0, 0, 1]);
    let mut byte = [0_u8];
    // SAFETY: each call takes a descriptor, an address of 16 bytes, or a buffer of one byte.
    unsafe {
        let socket = usize::try_from(call(CALLS[0], [2, 1, 0])).unwrap();
        assert_eq!(call(CALLS[1], [socket, address.as_ptr() as usize, 16]), 0);
        assert_eq!(call(CALLS[2], [socket, byte.as_mut_ptr() as usize, 1]), 1);
        call(CALLS[3], [socket, 0, 0]);
    }
    byte
}
"#;

    /// The server of [`UNSEEN`]: its port, and its answers. Each connection takes the first answer, and the last answer
    /// stays.
    fn serve() -> (String, std::sync::Arc<std::sync::Mutex<Vec<u8>>>) {
        use std::io::Write as _;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        let answers = std::sync::Arc::new(std::sync::Mutex::new(vec![b'a']));
        let served = std::sync::Arc::clone(&answers);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut answers = served.lock().unwrap();
                let answer = if answers.len() > 1 {
                    answers.remove(0)
                } else {
                    answers[0]
                };
                stream.unwrap().write_all(&[answer]).unwrap();
            }
        });
        (port, answers)
    }

    /// What one JSON run of `sr test -p util` with the server of `port`, the value `round` of `ROUND`, and `--verify-reuse`
    /// when `verify` gave: its exit code, the record of each case, the counts `verified` and `differed` of its `tests`
    /// record, and each SR5076.
    fn verified(
        scratch: &Scratch,
        (port, round): (&str, &str),
        verify: bool,
    ) -> (Option<i32>, Vec<Json>, (u64, u64), Vec<Json>) {
        let verify: &[&str] = if verify { &["--verify-reuse"] } else { &[] };
        let mut command = scratch.command(&[&["--format", "json", "test", "-p", "util"][..], verify].concat());
        let output = command.env("ANSWER_PORT", port).env("ROUND", round).output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let cases = records(&stdout, "case").into_iter().map(Json::parse).collect();
        let differed = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .filter(|diagnostic| diagnostic.get("code").text() == "SR5076")
            .collect();
        let tests = Json::parse(records(&stdout, "tests")[0]);
        let count = |key: &str| match tests.get(key) {
            Json::Number(count) => *count,
            other => panic!("{key}: {other:?}\n{stdout}"),
        };
        (
            output.status.code(),
            cases,
            (count("verified"), count("differed")),
            differed,
        )
    }

    /// The output of the first and of the last fresh run that the SR5076 `differed` names, each with its standard error
    /// after it, and the directory of those files below the scratch root `root`. The note names the four files.
    fn outputs(root: &std::path::Path, differed: &Json) -> (std::path::PathBuf, [String; 2]) {
        let notes = differed.get("notes").texts();
        let note = notes.iter().find_map(|note| {
            note.strip_prefix(
                "a record of a pass keeps no output, so these files keep \
                                                               the output of the first and of the last fresh run: ",
            )
        });
        let files: Vec<&str> = note
            .unwrap_or_default()
            .split(", ")
            .map(|file| file.trim_matches('`'))
            .collect();
        let names: Vec<&str> = files.iter().filter_map(|file| file.rsplit('/').next()).collect();
        assert_eq!(
            names,
            ["first.stdout", "first.stderr", "last.stdout", "last.stderr"],
            "{differed:?}"
        );
        assert!(
            files.iter().all(|file| file.starts_with("target/debug/verify-reuse/")),
            "{differed:?}"
        );
        let dir = root.join(files[0]).parent().unwrap().to_path_buf();
        let read = |file: &str| fs::read_to_string(dir.join(file)).unwrap();
        let both = ["first", "last"].map(|run| read(&format!("{run}.stdout")) + &read(&format!("{run}.stderr")));
        (dir, both)
    }

    /// The case of [`a_verification_runs_each_reused_pass_and_names_each_difference`]: it passes when the answer is `a`.
    const ASKS: &str = "#[test]\nfn asks() {\n    assert_eq!(&answer(), b\"a\");\n}\n";

    /// Contract: `sr test --verify-reuse` runs each case whose pass it would reuse in a fresh process, with no result from
    /// the store, and counts it. An equal outcome keeps the record. A fresh run that fails runs once more: two failures give
    /// SR5076 as a defect of reuse, and a pass then gives SR5076 for a flaky test. Each keeps the output of both fresh runs
    /// as files in `target/debug/`, and the record grants no later reuse. The case reaches a server through calls that the
    /// tracer does not see, so a pass stands after the server changes its answer. Catches a verification that takes its
    /// result from the store, a flaky test named as a defect of reuse, and a verification that drops an output. Oracle: the
    /// answers of the server, set by hand, and the panic of the fixture for the answer `b`.
    #[test]
    fn a_verification_runs_each_reused_pass_and_names_each_difference() {
        let scratch = reuse_cases("test-verify-reuse", &format!("{UNSEEN}\n{ASKS}"));
        let (port, answers) = serve();
        let answer = |given: &[u8]| *answers.lock().unwrap() = given.to_vec();
        let run = |round: &str, verify: bool| {
            let (code, cases, counts, differed) = verified(&scratch, (&port, round), verify);
            assert_eq!(cases.len(), 1, "{cases:?}");
            (code, cases.into_iter().next().unwrap(), counts, differed)
        };
        let reused = |case: &Json| *case.get("reused") != Json::Null;
        let failure = "left: [98]\n right: [97]";
        // The first run records the pass. The next reuses it.
        for expected in [false, true] {
            let (code, case, ..) = run("1", false);
            assert_eq!((code, reused(&case)), (Some(0), expected), "{case:?}");
        }
        // The server changes its answer, which no trace sees, so the pass stands.
        answer(b"b");
        let (code, case, ..) = run("1", false);
        assert_eq!((code, reused(&case)), (Some(0), true), "{case:?}");
        // Both fresh runs fail: a defect of reuse. No observed input differs, and both outputs stay.
        let (code, case, counts, differed) = run("1", true);
        assert_eq!(
            (code, counts, case.get("outcome").text(), differed.len()),
            (Some(1), (1, 1), "failed", 1)
        );
        let message = "`asks` of the test `cases` of `util` passed in its record, and failed in each fresh run";
        let same = "no observed input differs between the trace of the record and that of the last fresh run";
        assert_eq!(differed[0].get("message").text(), message);
        assert!(differed[0].get("notes").texts().contains(&same), "{:?}", differed[0]);
        let (_, [first, last]) = outputs(&scratch.0, &differed[0]);
        assert!(first.contains(failure) && last.contains(failure), "{first}\n{last}");
        // The record grants no later reuse: the next run runs the case.
        let (code, case, ..) = run("1", false);
        assert_eq!(
            (code, reused(&case), case.get("outcome").text()),
            (Some(1), false, "failed")
        );
        // A new key records a new pass. A verification that passes keeps the record, so the next run reuses it.
        answer(b"a");
        for expected in [false, true] {
            let (code, case, ..) = run("2", false);
            assert_eq!((code, reused(&case)), (Some(0), expected), "{case:?}");
        }
        let mut command = scratch.command(&["test", "-p", "util", "--verify-reuse"]);
        let output = command.env("ANSWER_PORT", &port).env("ROUND", "2").output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{stderr}");
        assert!(
            stderr.lines().any(|line| line == "Verified 1 reused pass · 0 differed"),
            "{stderr}"
        );
        let (code, case, ..) = run("2", false);
        assert_eq!((code, reused(&case)), (Some(0), true), "{case:?}");
        // The first fresh run fails and the second passes: a flaky test, not a defect of reuse.
        answer(b"ba");
        let (code, _, counts, differed) = run("2", true);
        let message = "`asks` of the test `cases` of `util` passed in its record, failed in a fresh run, and passed in a \
                   later fresh run";
        assert_eq!((code, counts, differed.len()), (Some(1), (1, 1), 1));
        assert_eq!(differed[0].get("message").text(), message);
        let (_, [first, last]) = outputs(&scratch.0, &differed[0]);
        assert!(first.contains(failure) && !last.contains("panicked"), "{first}\n{last}");
    }

    /// The cases of [`a_verification_runs_a_run_of_one_process_again`]. `asks` passes when the answer is `a`, and looks
    /// for the mark `ended` of its package. For the answer `c`, it writes that mark and passes, and its process then ends
    /// with 3 at its exit. `other` passes.
    const ENDS: &str = r#"unsafe extern "C" {
    fn atexit(each: extern "C" fn()) -> i32;
    fn _exit(code: i32) -> !;
}

extern "C" fn three() {
    // SAFETY: the process ends here, at its exit.
    unsafe { _exit(3) }
}

#[test]
fn asks() {
    let answer = answer();
    let mark = concat!(env!("CARGO_MANIFEST_DIR"), "/ended");
    if answer == *b"c" {
        std::fs::write(mark, "").unwrap();
        // SAFETY: the handler is a function of the C ABI with no argument.
        assert_eq!(unsafe { atexit(three) }, 0);
        return;
    }
    // A process after an end with 3 sees its mark, so it keys other inputs.
    std::hint::black_box(std::path::Path::new(mark).exists());
    assert_eq!(&answer, b"a");
}

#[test]
fn other() {
    assert!(std::env::var_os("ROUND").is_some());
}
"#;

    /// Contract: `sr test --verify-reuse` runs the run of one process of a group with `process = "shared"` fresh in place
    /// of its reuse, as it runs a case alone. Two fresh runs that fail give SR5076 as a defect of reuse, and a later
    /// pass gives SR5076 for a flaky test. A first process that ends with 3 after each case passed runs whole once more,
    /// because the pass of the record ended with 0. When that process ends with 0, SR5076 names each case as flaky, and
    /// the verification records no pass, also under the other key of the second process. Catches a verification that
    /// reuses the pass of a run of one process, one that counts no difference when only the process failed, and a pass
    /// that a verification run again records, which the next run reused. Oracle: the answers of the server, set by hand,
    /// and the end of the fixture for the answer `c`.
    #[test]
    fn a_verification_runs_a_run_of_one_process_again() {
        let scratch = reuse_cases("test-verify-tree", &format!("{UNSEEN}\n{ENDS}"));
        let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
        let group = "[test.groups.cases]\ntests = [\"crate:cases\"]\nprocess = \"shared\"\n";
        scratch.write("subrosa.toml", &format!("{root}\n{group}"));
        let (port, answers) = serve();
        let answer = |given: &[u8]| *answers.lock().unwrap() = given.to_vec();
        // The exit code, whether each case was reused, the counts of the verification, and the message of each SR5076.
        let run = |round: &str, verify: bool| {
            let (code, cases, counts, differed) = verified(&scratch, (&port, round), verify);
            let reused: Vec<bool> = cases.iter().map(|case| *case.get("reused") != Json::Null).collect();
            let messages: Vec<String> = (differed.iter())
                .map(|differed| differed.get("message").text().to_owned())
                .collect();
            (code, reused, counts, messages)
        };
        let (each, flaky) = (
            "passed in its record, and failed in each fresh run",
            "passed in its record, failed in a fresh run, and passed in a later fresh run",
        );
        let case = |name: &str, how: &str| format!("`{name}` of the test `cases` of `util` {how}");
        // The first run records both cases together.
        for expected in [false, true] {
            let (code, reused, ..) = run("1", false);
            assert_eq!((code, reused), (Some(0), vec![expected; 2]));
        }
        answer(b"b");
        assert_eq!(run("1", false).1, [true, true]);
        // Both fresh runs of `asks` fail: a defect of reuse. The next run runs the process.
        let (code, _, counts, messages) = run("1", true);
        assert_eq!((code, counts, messages), (Some(1), (2, 1), vec![case("asks", each)]));
        let (code, reused, ..) = run("1", false);
        assert_eq!((code, reused), (Some(1), vec![false; 2]));
        // A new key records a new pass. The first fresh run of `asks` fails, and its retry passes: a flaky test.
        answer(b"a");
        for expected in [false, true] {
            assert_eq!(run("2", false).1, [expected; 2]);
        }
        answer(b"ba");
        let (code, _, counts, messages) = run("2", true);
        assert_eq!((code, counts, messages), (Some(1), (2, 1), vec![case("asks", flaky)]));
        // Each case passes, the first process ends with 3, and the whole process runs once more and ends with 0. The pass
        // of the record ended with 0, so each case differed, and the second process, which saw the mark of the first and
        // so keys other inputs, records no pass. Both outputs of the process are in one directory.
        answer(b"a");
        for expected in [false, true] {
            assert_eq!(run("3", false).1, [expected; 2]);
        }
        answer(b"ca");
        let (code, _, counts, differed) = verified(&scratch, (&port, "3"), true);
        let ended = "passed in its record and in each fresh run, a fresh process ended with exit 3, and a later one with \
                     exit 0";
        let messages: Vec<&str> = differed.iter().map(|differed| differed.get("message").text()).collect();
        assert_eq!((code, counts), (Some(1), (2, 2)));
        assert_eq!(messages, [case("asks", ended), case("other", ended)]);
        let (dirs, _): (Vec<_>, Vec<_>) = differed.iter().map(|differed| outputs(&scratch.0, differed)).unzip();
        assert_eq!(dirs[0], dirs[1]);
        assert_eq!(run("3", false).1, [false; 2]);
    }

    /// The cases of [`a_verification_keeps_the_output_of_each_case_apart`]: two names that clean to `__`, and two that clean
    /// to `a__b`. Each passes when the answer is `a`.
    const APART: &str = "#[test]\nfn 加算() {\n    assert_eq!(&answer(), b\"a\");\n}\n\n#[test]\nfn 減算() {\n    \
                     assert_eq!(&answer(), b\"a\");\n}\n\nmod a {\n    #[test]\n    fn b() {\n        \
                     assert_eq!(&super::answer(), b\"a\");\n    }\n}\n\n#[test]\nfn a__b() {\n    \
                     assert_eq!(&answer(), b\"a\");\n}\n";

    /// Contract: each case that differs in one verification keeps its outputs in a directory of its own. A name of a
    /// directory cleans each character that a file name can hold badly, so two names can clean to one text: `加算` and
    /// `減算`, `a::b` and `a__b`. Catches a second case of one cleaned name that removes the outputs of the first, and two
    /// SR5076 that name the same files. Oracle: the header of the failure that libtest prints for each case, by its name.
    #[test]
    fn a_verification_keeps_the_output_of_each_case_apart() {
        let scratch = reuse_cases("test-verify-apart", &format!("{UNSEEN}\n{APART}"));
        let (port, answers) = serve();
        assert_eq!(verified(&scratch, (&port, "1"), false).0, Some(0));
        *answers.lock().unwrap() = b"b".to_vec();
        let (code, _, counts, differed) = verified(&scratch, (&port, "1"), true);
        assert_eq!((code, counts, differed.len()), (Some(1), (4, 4), 4));
        let mut kept: Vec<(String, std::path::PathBuf)> = differed
            .iter()
            .map(|differed| {
                let message = differed.get("message").text();
                let name = message.split('`').nth(1).unwrap().to_owned();
                let (dir, [first, _]) = outputs(&scratch.0, differed);
                assert!(first.contains(&format!("---- {name} stdout ----")), "{name}: {first}");
                (name, dir)
            })
            .collect();
        kept.sort();
        let names: Vec<&str> = kept.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["a::b", "a__b", "加算", "減算"]);
        let dirs: std::collections::BTreeSet<_> = kept.iter().map(|(_, dir)| dir).collect();
        assert_eq!(dirs.len(), 4, "{kept:?}");
    }
}

/// The cases of [`a_case_whose_fixture_is_gone_at_its_end_keeps_no_pass`]: each finds or reads its fixture, then
/// removes it through a link below the store.
#[cfg(unix)]
const GONE_CASES: &str = r#"fn remove(fixture: &str) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let alias = dir.parent().unwrap().join("store").join(fixture);
    std::os::unix::fs::symlink(dir, &alias).unwrap();
    std::fs::remove_file(alias.join(fixture)).unwrap();
    std::fs::remove_file(&alias).unwrap();
}

#[test]
fn finds_fixture() {
    assert!(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/found")).exists());
    remove("found");
}

#[test]
fn reads_fixture() {
    std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/read")).unwrap();
    remove("read");
}
"#;

/// The reuse of a test case keeps no pass of a case whose fixture is gone at the end of its run. One case finds
/// its fixture, and the other reads its fixture. Each removes it through a link below the store, which the tracer does
/// not record, as a process outside the run does. Catches a pass that its key records with the fixture absent, which
/// the next run reuses while the case fails. The first run traces each case. The next finds no fixture.
#[cfg(unix)]
#[test]
fn a_case_whose_fixture_is_gone_at_its_end_keeps_no_pass() {
    let scratch = reuse_cases("test-reuse-gone", GONE_CASES);
    let run = |code: i32, outcome: &str| {
        let ran = scratch.sr(&["--format", "json", "test", "-p", "util"]);
        let stdout = String::from_utf8(ran.stdout).unwrap();
        let mut cases: Vec<(String, String, bool)> = (records(&stdout, "case").into_iter().map(Json::parse))
            .map(|case| {
                let (name, ran) = (case.get("name").text(), case.get("outcome").text());
                (name.to_owned(), ran.to_owned(), *case.get("reused") != Json::Null)
            })
            .collect();
        cases.sort();
        let each = ["finds_fixture", "reads_fixture"].map(|name| (name.to_owned(), outcome.to_owned(), false));
        assert_eq!((ran.status.code(), cases), (Some(code), each.to_vec()), "{stdout}");
    };
    scratch.write("util/found", "");
    scratch.write("util/read", "");
    run(0, "passed");
    run(1, "failed");
}

/// The case of [`a_case_keeps_its_pass_when_the_directory_of_an_absent_path_gains_an_entry`]: it looks for a file that
/// is absent, then makes and removes another entry of the same directory through a link below the store.
#[cfg(unix)]
const ABSENT_CASE: &str = r#"#[test]
fn finds_no_entry() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    assert!(!dir.join("absent").exists());
    let alias = dir.parent().unwrap().join("store").join("alias");
    std::os::unix::fs::symlink(dir, &alias).unwrap();
    std::fs::write(alias.join("other"), "").unwrap();
    std::fs::remove_file(alias.join("other")).unwrap();
    std::fs::remove_file(&alias).unwrap();
}
"#;

/// Contract (the reuse of a test case): a lookup that found no entry keeps its pass while the path stays absent. Its
/// directory can gain and lose each other entry, as `/tmp` does while a case runs. The case changes its directory
/// through a link below the store, which the tracer does not record, as a process outside the run does. Catches a
/// pass that the time of the directory of an absent path refuses, which never lets the case be reused beside
/// another process. The first run records the clean pass. The second reuses it.
#[cfg(unix)]
#[test]
fn a_case_keeps_its_pass_when_the_directory_of_an_absent_path_gains_an_entry() {
    let scratch = reuse_cases("test-reuse-absent", ABSENT_CASE);
    age(&scratch.0);
    for reused in [false, true] {
        let ran = scratch.sr(&["--format", "json", "test", "-p", "util"]);
        let stdout = String::from_utf8(ran.stdout).unwrap();
        let cases: Vec<(String, bool)> = (records(&stdout, "case").into_iter().map(Json::parse))
            .map(|case| (case.get("outcome").text().to_owned(), *case.get("reused") != Json::Null))
            .collect();
        assert_eq!(
            (ran.status.code(), cases),
            (Some(0), vec![("passed".to_owned(), reused)]),
            "{stdout}"
        );
    }
}

/// A case can read an inherited variable by enumerating the environment.
/// A cached pass must fail when the variable changes and the assertion becomes false.
/// The fixture asserts the inherited value is `before`. A reused pass would conceal the changed value.
#[test]
fn a_case_that_enumerates_its_environment_sees_a_changed_value() {
    let cases = r#"#[test]
fn reads_environment() {
    let value = std::env::vars_os().find(|(name, _)| name == "SR_CASE_VALUE").unwrap().1;
    assert_eq!(value, "before");
}
"#;
    let scratch = reuse_cases("test-enumerated-variable", cases);
    let manifest = scratch.0.join("subrosa.toml");
    let mut text = fs::read_to_string(&manifest).unwrap();
    text.push_str("\n[profile.test]\ndebug = \"none\"\n");
    scratch.write("subrosa.toml", &text);
    age(&scratch.0);
    let run = |value, code, outcome| {
        let ran = scratch
            .command(&["--format", "json", "test", "-p", "util", "test:reads_environment"])
            .env("SR_CASE_VALUE", value)
            .output()
            .unwrap();
        let stdout = String::from_utf8(ran.stdout).unwrap();
        let cases = records(&stdout, "case");
        let [case] = cases.as_slice() else { panic!("{stdout}") };
        let case = Json::parse(case);
        assert_eq!(
            (ran.status.code(), case.get("name").text(), case.get("outcome").text()),
            (Some(code), "reads_environment", outcome),
            "{stdout}"
        );
    };
    run("before", 0, "passed");
    run("before", 0, "passed");
    run("after", 1, "failed");
}

/// A case keys each variable that it reads, and its whole environment only when it reads that. Another value of a
/// variable that no case reads, as a new terminal session gives, keeps the pass. On Linux the C library gives the
/// environment in a variable that no hook sees, so the case runs again there. Catches a pass keyed by the whole
/// environment of each case, which a new shell or another agent loses. Oracle: the `reused` field of the case
/// record and the rule of the host identify when a changed environment permits reuse.
#[test]
fn a_case_that_reads_no_variable_keeps_its_pass_when_another_value_changes() {
    let scratch = reuse_cases(
        "test-unread-variable",
        "#[test]\nfn adds() {\n    assert_eq!(1 + 1, 2);\n}\n",
    );
    age(&scratch.0);
    let reused = |value| {
        let ran = scratch
            .command(&["--format", "json", "test", "-p", "util", "test:adds"])
            .env("SR_CASE_SESSION", value)
            .output()
            .unwrap();
        let stdout = String::from_utf8(ran.stdout).unwrap();
        let cases = records(&stdout, "case");
        let [case] = cases.as_slice() else { panic!("{stdout}") };
        let case = Json::parse(case);
        assert_eq!(
            (ran.status.code(), case.get("outcome").text()),
            (Some(0), "passed"),
            "{stdout}"
        );
        (*case.get("reused") != Json::Null, stdout)
    };
    // The first repeat reuses the pass.
    let runs = [("one", false), ("one", true), ("two", !cfg!(target_os = "linux"))];
    for (value, expected) in runs {
        let (reused, stdout) = reused(value);
        assert_eq!(reused, expected, "{value}: {stdout}");
    }
}

/// The workspace of a test of the cost of reuse: the crate `cases` of the package `util` holds `cases`.
fn reuse_cases(name: &str, cases: &str) -> Scratch {
    let scratch = Scratch::new(name);
    let root = format!(
        "[workspace]\nmembers = [\"util\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.util]\nkind = \"lib\"\ntest = false\ndoctest = false\n\n\
         [crates.cases]\nkind = \"test\"\npath = \"cases.rs\"\n",
    );
    scratch.write("util/cases.rs", cases);
    scratch
}

/// The case of [`a_binary_whose_traced_run_wins_nothing_runs_with_no_trace_while_its_digest_stays`]: it reads the realtime
/// clock and passes.
const UNREUSABLE_CASE: &str = r#"const VERSION: &str = "one";

#[test]
fn reads_clock() {
    assert!(!VERSION.is_empty() && std::time::SystemTime::now() > std::time::UNIX_EPOCH);
}
"#;

/// A binary whose traced cases gave no reusable pass and no failure skips the trace until its digest changes.
/// Catches a binary that traces the same unreusable cases on every run. A traced case reports its seed.
#[test]
fn a_binary_whose_traced_run_wins_nothing_runs_with_no_trace_while_its_digest_stays() {
    let scratch = reuse_cases("test-reuse-untraced", UNREUSABLE_CASE);
    let traced = || -> bool {
        let output = scratch.sr(&["--format", "json", "test", "-p", "util"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        let cases: Vec<Json> = records(&stdout, "case").into_iter().map(Json::parse).collect();
        assert_eq!(cases.len(), 1, "{stdout}");
        *cases[0].get("seed") != Json::Null
    };
    assert_eq!([traced(), traced()], [true, false]);
    scratch.write("util/cases.rs", &UNREUSABLE_CASE.replace("\"one\"", "\"two\""));
    assert_eq!([traced(), traced()], [true, false]);
}

/// The cases of [`a_static_test_binary_reuses_each_clean_pass_that_reads_no_realtime_clock`]. A static image maps no
/// C library.
#[cfg(target_os = "linux")]
const STATIC_CASES: &str = r#"#[test]
fn reads_no_clock() {
    assert_eq!(std::hint::black_box(2) + 2, 4);
}

#[test]
fn reads_the_clock() {
    assert!(std::time::SystemTime::now() > std::time::UNIX_EPOCH);
    assert!(!std::fs::read_to_string("/proc/self/maps").unwrap().contains("libc.so"));
}
"#;

/// Contract (`src/sys/process/supervise.rs`): reuse holds for a static test binary. subrosa supervises the
/// first process of each case, and the exec of each image drops its vDSO, so each clock read is a call that the filter
/// sees. A case that read no realtime clock is reused on a run with no change, and a case that read it runs again. A
/// new binary records clean passes on its first run. Catches a static first process that
/// writes no record, a record that marks the clock or entropy of each static program, and a realtime read through the
/// vDSO that no record marks. Oracle: the fixture by hand: one case reads the realtime clock.
#[cfg(target_os = "linux")]
#[test]
fn a_static_test_binary_reuses_each_clean_pass_that_reads_no_realtime_clock() {
    let scratch = reuse_cases("test-reuse-static", STATIC_CASES);
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write(
        "subrosa.toml",
        &format!("{root}\n[target.\"cfg(all())\"]\nrustflags = [\"-C\", \"target-feature=+crt-static\"]\n"),
    );
    // The cases of a run that the store reused, by name, sorted.
    let reused = || -> Vec<String> {
        let output = scratch.sr(&["--format", "json", "test", "-p", "util"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        let mut reused: Vec<String> = (records(&stdout, "case").into_iter().map(Json::parse))
            .filter(|case| *case.get("reused") != Json::Null)
            .map(|case| case.get("name").text().to_owned())
            .collect();
        reused.sort();
        reused
    };
    assert_eq!([reused(), reused()], [Vec::new(), vec!["reads_no_clock".to_owned()]]);
}

/// A new cgroup `name` of the memory controller of Linux for a test of memory, with a limit of `bytes`
/// and no swap. It is a child of the nearest ancestor of the cgroup of this process that gives the controller to its
/// children and takes a new child, as `sys::process` places the cgroup of each action and case. A command runs in its
/// child `run`, so that the cgroup can give the controller to the cgroup of each action and case. A host with no such
/// ancestor fails the test with that cause.
#[cfg(target_os = "linux")]
fn memory_cgroup(name: &str, bytes: u64) -> PathBuf {
    let own = fs::read_to_string("/proc/self/cgroup").unwrap();
    let path = (own.lines().find_map(|line| line.strip_prefix("0::")))
        .unwrap_or_else(|| panic!("the test needs cgroup v2, and `/proc/self/cgroup` holds no `0::` line: {own}"));
    let mut dir = Path::new("/sys/fs/cgroup").join(path.trim_start_matches('/'));
    let group = loop {
        let control = fs::read_to_string(dir.join("cgroup.subtree_control")).unwrap_or_default();
        if control.split_whitespace().any(|controller| controller == "memory") && fs::create_dir(dir.join(name)).is_ok()
        {
            break dir.join(name);
        }
        assert!(
            dir.pop() && dir.starts_with("/sys/fs/cgroup"),
            "the test needs a delegated memory controller of cgroup v2, and no ancestor of `{path}` gives it to a new \
             child"
        );
    };
    fs::write(group.join("memory.max"), bytes.to_string()).unwrap();
    match fs::write(group.join("memory.swap.max"), "0") {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let meminfo = fs::read_to_string("/proc/meminfo").unwrap();
            let swap = meminfo
                .lines()
                .find_map(|line| line.strip_prefix("SwapTotal:"))
                .unwrap_or_default();
            assert_eq!(
                swap.trim(),
                "0 kB",
                "the cgroup has no swap limit, and the host has swap"
            );
        }
        Err(error) => panic!("cannot set the swap limit of the cgroup: {error}"),
    }
    fs::write(group.join("cgroup.subtree_control"), "+memory").unwrap();
    fs::create_dir(group.join("run")).unwrap();
    group
}

/// Runs `command` inside the fixture's memory limit. Its private admission root keeps other commands and their peaks out.
#[cfg(target_os = "linux")]
fn inside(command: &Command, group: &Path, admission: &Path) -> Command {
    let mut shell = Command::new("/bin/sh");
    shell
        .args(["-c", "echo $$ > \"$0\" && exec \"$@\""])
        .arg(group.join("run/cgroup.procs"))
        .arg(command.get_program())
        .args(command.get_args())
        .env_clear();
    for (key, value) in command.get_envs() {
        if let Some(value) = value {
            shell.env(key, value);
        }
    }
    shell.env("SUBROSA_ADMISSION", admission);
    if let Some(dir) = command.get_current_dir() {
        shell.current_dir(dir);
    }
    shell
}

/// Counts memory exhaustion and victims inside the fixture's action subtree. A victim elsewhere stays unexplained.
#[cfg(target_os = "linux")]
fn recovery_events(group: &Path) -> std::io::Result<(u64, u64)> {
    let events = fs::read_to_string(group.join("sr-actions/memory.events"))?;
    let count = |name| {
        events
            .lines()
            .filter_map(|line| line.split_once(' '))
            .find_map(|(key, value)| (key == name).then_some(value))
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("invalid {name} in {events}")))
    };
    Ok((count("oom")?, count("oom_kill")?))
}

/// Gives the CI step the kernel victim count of a recovery fixture that passed all its assertions.
#[cfg(target_os = "linux")]
fn report_victims(group: &Path, victims: u64) {
    if let Some(path) = std::env::var_os("SUBROSA_CI_OOM_REPORT") {
        use std::io::Write as _;
        let name = group.file_name().unwrap().to_string_lossy();
        fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(format!("{victims} {name}\n").as_bytes())
            .unwrap();
    }
}

/// Removes the cgroup `group` and each cgroup below it. Each process that is still in one, such as the admission service
/// that a command started there and that serves other commands, moves to the cgroup of this process first.
#[cfg(target_os = "linux")]
fn remove_cgroup(group: &Path) {
    for entry in fs::read_dir(group).unwrap().flatten() {
        if entry.file_type().unwrap().is_dir() {
            remove_cgroup(&entry.path());
        }
    }
    let own = fs::read_to_string("/proc/self/cgroup").unwrap();
    let own = own
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .unwrap()
        .trim_start_matches('/');
    let procs = Path::new("/sys/fs/cgroup").join(own).join("cgroup.procs");
    for process in fs::read_to_string(group.join("cgroup.procs")).unwrap().lines() {
        // A process that ended in the meantime has nothing to move.
        drop(fs::write(&procs, process));
    }
    fs::remove_dir(group).unwrap_or_else(|error| panic!("cannot remove the cgroup `{}`: {error}", group.display()));
}

/// Contract: `sr test` keeps the expected peaks of the cases that run at
/// once within the action capacity of the host. A case that the kernel kills for memory beside other cases runs once
/// more alone, with SR5068, and its history keeps its peak, so the next run starts it alone. Catches cases that run at
/// once past the memory of the host, a killed case that fails or reruns in silence, and a peak that the history does
/// not keep. Oracle: the limit of the host, by hand. The test runs `sr test --set jobs=2` in a cgroup of 2 GiB with no
/// swap, so the capacity is 2 GiB less the reserve of 512 MiB, and each case with no record counts as 768 MiB. The two
/// cases of the fixture each touch 1100 MiB. In the first run, both start and meet at a mark. The kernel kills one of
/// them, or both when a second OOM comes before the first victim frees its memory. In the second run, each case expects
/// about 1.4 GiB, so they run one at a time, and each fails when the other runs.
#[cfg(target_os = "linux")]
#[test]
fn cases_past_the_memory_of_the_host_run_one_at_a_time() {
    let scratch = Scratch::new("test-memory");
    let root = format!(
        "[workspace]\nmembers = [\"util\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.util]\nkind = \"lib\"\ntest = false\ndoctest = false\n\n\
         [crates.big]\nkind = \"test\"\npath = \"cases/big.rs\"\n",
    );
    // Each case marks that it is present. With `meet`, it waits for the other, so both touch their memory at once.
    // Without it, a mark shows that it runs, and it fails when the mark of the other shows. It holds its memory until the
    // other touched its own, or for 2 s, as the kernel can kill the other first.
    let case = r#"use std::{path::Path, thread::sleep, time::{Duration, Instant}};

fn case(name: &str, other: &str) {
    let marks = Path::new(env!("CARGO_MANIFEST_DIR")).join("marks");
    let mark = |what: &str, who: &str| marks.join(format!("{what}-{who}"));
    let meet = marks.join("meet").exists();
    std::fs::write(mark("present", name), "").unwrap();
    let end = Instant::now() + Duration::from_secs(60);
    while meet && !mark("present", other).exists() {
        assert!(Instant::now() < end, "the other case does not run at once");
        sleep(Duration::from_millis(10));
    }
    if !meet {
        std::fs::write(mark("running", name), "").unwrap();
    }
    let memory = vec![1u8; 1100 << 20];
    std::fs::write(mark("touched", name), "").unwrap();
    let end = Instant::now() + Duration::from_secs(2);
    while Instant::now() < end && !mark("touched", other).exists() {
        assert!(meet || !mark("running", other).exists(), "the other case runs at once");
        sleep(Duration::from_millis(10));
    }
    std::hint::black_box(&memory);
    if !meet {
        std::fs::remove_file(mark("running", name)).unwrap();
    }
}

#[test]
fn one() {
    case("one", "two");
}

#[test]
fn two() {
    case("two", "one");
}
"#;
    scratch.write("util/cases/big.rs", case);
    let group = memory_cgroup(&format!("sr-test-memory-{}", std::process::id()), 2 << 30);
    let admission = scratch.0.parent().unwrap().join("m");
    let marks = scratch.0.join("util/marks");
    let mut runs = Vec::new();
    let mut victims = Vec::new();
    for meet in [true, false] {
        drop(fs::remove_dir_all(&marks));
        fs::create_dir_all(&marks).unwrap();
        if meet {
            fs::write(marks.join("meet"), "").unwrap();
        }
        let output = bounded(&mut inside(
            &scratch.command(&["test", "--set", "jobs=2"]),
            &group,
            &admission,
        ));
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let reran = stderr
            .lines()
            .filter(|line| line.starts_with("warning[SR5068]: `"))
            .count();
        runs.push((output.status.code(), stderr.ends_with(" · 2 tests passed\n"), reran > 0));
        eprintln!("{stderr}");
        victims.push(recovery_events(&group));
    }
    super::scratch::end_services(&admission).unwrap();
    remove_cgroup(&group);
    assert_eq!(runs, [(Some(0), true, true), (Some(0), true, false)]);
    let victims = victims.into_iter().collect::<std::io::Result<Vec<_>>>().unwrap();
    let (exhausted, killed) = victims[0];
    assert!(exhausted > 0 && killed > 0, "the fixture must exhaust its memory limit");
    assert_eq!(
        victims[1], victims[0],
        "the second run exhausted its action limit again"
    );
    report_victims(&group, killed);
}

/// Contract: the actions that run at once share one memory limit, the action capacity, in a group that holds no
/// process of `sr`. So at that limit the kernel kills an action, and `sr` never dies. The action runs once more, alone,
/// and the build passes. Catches limits that let the kernel kill `sr` at the limit of the build, a kill that fails the
/// build, a retry that waits with no end, and a retry beside the other action. Oracle: the limit, by hand. The build
/// runs in a cgroup of 2 GiB with no swap, so the action capacity is 1536 MiB. Two build scripts start, meet at a mark,
/// read the limit of the group of their group, and touch 1100 MiB each, 2200 MiB together. A script that runs once
/// more finds the lock of the other free.
#[cfg(target_os = "linux")]
#[test]
fn an_action_that_the_host_kills_for_memory_runs_once_more_alone() {
    let scratch = Scratch::new("action-memory");
    let ws = scratch.0.join("ws");
    let marks = ws.join("marks");
    fs::create_dir_all(&marks).unwrap();
    let root = format!(
        "[workspace]\nmembers = [\"one\", \"two\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    fs::write(ws.join("subrosa.toml"), root).unwrap();
    // A script that runs again finds its own mark `present`. It checks the lock of the other, which the kernel frees at
    // the end of each process. The first run of each waits for the other, and holds its memory until the other touched
    // its own, or for 2 s, as the kernel can kill the other first.
    let script = r#"use std::{fs::File, path::Path, thread::sleep, time::{Duration, Instant}};

fn main() {
    let mark = |what: &str, who: &str| Path::new(@marks@).join(format!("{what}-{who}"));
    let again = mark("present", "@name@").exists();
    let lock = File::create(mark("lock", "@name@")).unwrap();
    lock.lock().unwrap();
    std::fs::write(mark("present", "@name@"), "").unwrap();
    let end = Instant::now() + Duration::from_secs(60);
    while !again && !mark("present", "@other@").exists() {
        assert!(Instant::now() < end, "the other build script does not run at once");
        sleep(Duration::from_millis(10));
    }
    let other = File::open(mark("lock", "@other@")).unwrap();
    assert!(!again || other.try_lock().is_ok(), "the retry runs beside the other build script");
    if !again {
        let own = std::fs::read_to_string("/proc/self/cgroup").unwrap();
        let group = own.lines().find_map(|line| line.strip_prefix("0::")).unwrap();
        let actions = std::path::Path::new(group).parent().unwrap().display().to_string();
        let limit = std::fs::read_to_string(format!("/sys/fs/cgroup{actions}/memory.max")).unwrap();
        std::fs::write(mark("limit", "@name@"), limit.trim()).unwrap();
    }
    let memory = vec![1u8; 1100 << 20];
    std::fs::write(mark("touched", "@name@"), "").unwrap();
    let end = Instant::now() + Duration::from_secs(2);
    while !again && Instant::now() < end && !mark("touched", "@other@").exists() {
        sleep(Duration::from_millis(10));
    }
    std::hint::black_box(&memory);
}
"#;
    for (name, other) in [("one", "two"), ("two", "one")] {
        let script = (script.replace("@marks@", &format!("{marks:?}")))
            .replace("@name@", name)
            .replace("@other@", other);
        fs::create_dir_all(ws.join(name).join("src")).unwrap();
        fs::write(
            ws.join(name).join("subrosa.toml"),
            format!("[package]\nname = \"{name}\"\n"),
        )
        .unwrap();
        fs::write(ws.join(name).join("src/lib.rs"), "").unwrap();
        fs::write(ws.join(name).join("build.rs"), script).unwrap();
    }
    let group = memory_cgroup(&format!("sr-test-action-memory-{}", std::process::id()), 2 << 30);
    let admission = scratch.0.parent().unwrap().join("m");
    let trace = scratch.0.join("trace.json");
    let mut command = scratch.command(&["--trace", trace.to_str().unwrap(), "build"]);
    let output = bounded(&mut inside(command.current_dir(&ws), &group, &admission));
    let events = recovery_events(&group);
    super::scratch::end_services(&admission).unwrap();
    remove_cgroup(&group);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (exhausted, victims) = events.unwrap();
    let killed = fs::read_to_string(&trace).unwrap().matches("\"oom\":true").count();
    let limits = ["one", "two"].map(|name| {
        let limit = fs::read_to_string(marks.join(format!("limit-{name}"))).unwrap();
        limit.parse::<u64>().unwrap()
    });
    assert_eq!(
        ((1..=2).contains(&killed), limits),
        (true, [1536 << 20; 2]),
        "{killed} kills, limits {limits:?}"
    );
    assert!(
        exhausted > 0 && victims >= killed as u64,
        "{victims} kernel victims, {killed} recovered actions"
    );
    report_victims(&group, victims);
}

/// A build script that exhausts memory alone gets SR5009 with the observed peak. A signal alone cannot identify memory.
#[cfg(target_os = "linux")]
#[test]
fn an_oversized_build_script_reports_the_kernel_memory_verdict() {
    let scratch = Scratch::new("terminal-memory");
    scratch.write(
        "util/build.rs",
        r#"fn main() {
        let mut bytes = vec![0u8; 1740 << 20];
        for page in bytes.chunks_mut(4096) { page[0] = 1; }
        std::hint::black_box(bytes);
    }"#,
    );
    let group = memory_cgroup(&format!("sr-test-terminal-memory-{}", std::process::id()), 2 << 30);
    let admission = scratch.0.parent().unwrap().join("m");
    let output = bounded(&mut inside(
        &scratch.command(&["build", "-p", "util"]),
        &group,
        &admission,
    ));
    let events = recovery_events(&group);
    super::scratch::end_services(&admission).unwrap();
    remove_cgroup(&group);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    let (_, tail) = stderr
        .split_once("error[SR5009]: the build script of `util` failed: the kernel killed it for memory at a peak of ")
        .expect(&stderr);
    let (peak, _) = tail.split_once(" MiB, with no more room alone").expect(&stderr);
    assert!(peak.parse::<u64>().unwrap() > 0, "{stderr}");
    let (_, victims) = events.unwrap();
    assert!(victims > 0);
    report_victims(&group, victims);
}
