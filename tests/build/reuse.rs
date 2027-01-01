//! The reuse of the pass of a test case, and the trace that keys it.

use super::Scratch;
use super::age;
#[cfg(target_os = "linux")]
use super::bounded;
use super::json::Json;
use super::link_dir;
use super::manifest;
use super::pinned;
use super::records;
use super::store::deps;
#[cfg(unix)]
use super::tag;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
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
    let wrap = "fn main() {\n    let mut args: Vec<_> = std::env::args_os().skip(2).collect();\n    \
                if args.iter().any(|arg| arg == \"--list\") && std::env::var_os(\"OMIT_INPUT\").is_some() {\n        \
                    args.extend([\"--skip\", \"reads_input\"].map(std::ffi::OsString::from));\n    }\n    \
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
    // With no change, no clean case starts a process: `sleeps` runs past `slow` when it runs. On a loaded host, a case
    // that always runs can pass it too.
    manifest("one", "slow = 1\n");
    let (shown, stdout) = run(&[], None);
    assert_eq!(shown, but(&[]), "{stdout}");
    assert!(!stdout.contains("a run of `sleeps` "), "{stdout}");
    assert_eq!(explain(&scratch, "test:fails").get("previous").text(), "failed");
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
    let changed_env = explain(&scratch, "test:reads_variable");
    assert_eq!(changed_env.get("environment").get("added").texts(), ["REUSE_VALUE"]);
    assert_eq!(
        changed_env.get("previous").text(),
        if cfg!(target_os = "linux") {
            "environment-changed"
        } else {
            "variable-changed"
        }
    );
    if cfg!(target_os = "linux") {
        assert_eq!(changed_env.get("input"), &Json::Null);
    } else {
        assert_eq!(changed_env.get("input").text(), "REUSE_VALUE");
    }
    assert_eq!(reused(&[], Some("set")), but(&[]));
    manifest("two", "slow = 1\n");
    assert_eq!(reused(&[], Some("set")), changed("reads_declared"));
    assert_eq!(reused(&[], Some("set")), but(&[]));
    // A changed binary records fresh passes.
    scratch.write("util/cases.rs", &REUSE_CASES.replace("\"one\"", "\"two\""));
    assert_eq!(reused(&[], Some("set")), but(&clean));
    assert_eq!(reused(&[], Some("set")), but(&[]));
    // A line of the history that failed with the key of the pass of `reads_input`, as a run beside this one leaves it.
    // The note holds its key, its payload, then the BLAKE3 of both. A case of the payload starts 63 bytes before its
    // name with its outcome (0 passed, 1 failed), then its flags, whose bit 0 marks it flaky.
    let named = [&11_u32.to_le_bytes()[..], b"reads_input"].concat();
    let (note, at) = (fs::read_dir(scratch.0.join("store/history-v7")).unwrap().flatten())
        .find_map(|entry| {
            let at = fs::read(entry.path())
                .unwrap()
                .windows(15)
                .position(|bytes| bytes == named)?;
            Some((entry.path(), at - 59))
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
    assert_eq!(explain(&scratch, "reads_input").get("previous").text(), "flaky");
    scratch.write("util/input.txt", "ok three\n");
    assert_eq!(reused(&[], Some("set")), but(&["reads_input"]));
    assert_eq!(reused(&[], Some("set")), but(&[]));
    // Lowering the timeout invalidates the old pass even when the launch and its inputs match. On a loaded host, the pass
    // of another case can take longer than 1 s too.
    manifest(
        "two",
        "\n[test.groups.lowered]\ntests = [\"test:sleeps\"]\ntimeout = 1\n",
    );
    let (repeated, timed) = run(&[], Some("set"));
    assert_eq!(repeated, but(&["sleeps"]), "{timed}");
    assert_eq!(explain(&scratch, "sleeps").get("previous").text(), "timeout");
    manifest("two", "slow = 1\n");
    // A local toolchain whose `rustc` runs the pinned one has another identity.
    let linked = scratch.0.join("linked");
    super::support::linked(&linked, pinned::sysroot(), &[]);
    let key = format!("toolchains.{}={}", pinned::channel(), linked.display());
    assert_eq!(reused(&["--set", &key], Some("set")), but(&clean));
    assert_eq!(reused(&["--set", &key], Some("set")), but(&[]));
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
    // Only the runner reads OMIT_INPUT, and only for the list. A static inventory still runs reads_input.
    let listed = scratch
        .command(&["--format", "json", "test", "-p", "util"])
        .env("REUSE_VALUE", "set")
        .env("OMIT_INPUT", "1")
        .output()
        .unwrap();
    let text = String::from_utf8(listed.stdout).unwrap();
    let names: Vec<_> = records(&text, "case")
        .into_iter()
        .map(|line| Json::parse(line).get("name").text().to_owned())
        .collect();
    assert!(
        names.contains(&"reads_variable".to_owned()) && !names.contains(&"reads_input".to_owned()),
        "{text}"
    );
}

/// Contract: `--seed` with another value runs only the tests that took random data, and a pass of each other test stands
/// for each seed. Catches a scheduled job that looks for new random cases and runs the whole suite. Oracle: the fixture,
/// by hand: one of its two cases makes a `RandomState`.
#[test]
fn another_seed_runs_only_the_cases_that_take_random_data() {
    let cases = "#[test]\nfn plain() {}\n\n#[test]\nfn random() {\n    let _ = std::hash::RandomState::new();\n}\n";
    for (supervised, scratch) in traced_cases("test-reuse-seed", cases) {
        for (seed, passes) in [("1", &[][..]), ("2", &["plain"]), ("2", &["plain", "random"])] {
            let output = scratch.sr(&["--format", "json", "test", "--seed", seed]);
            let text = String::from_utf8(output.stdout).unwrap();
            assert_eq!(output.status.code(), Some(0), "{text}");
            let reused: Vec<String> = (records(&text, "case").into_iter().map(Json::parse))
                .filter(|case| *case.get("reused") != Json::Null)
                .map(|case| case.get("name").text().to_owned())
                .collect();
            assert_eq!(reused, passes, "supervised {supervised}, seed {seed}: {text}");
        }
    }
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
    let sr = crate::support::executable();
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

/// The case of [`a_case_that_runs_a_nested_build_stands_for_its_run`]: it asks `rustc` for its sysroot, as
/// [`pinned::sysroot`] does. Then it builds a package with a build script in its temporary directory through a nested
/// subrosa, whose store is there too.
const NESTED_BUILD_CASE: &str = r#"
#[test]
fn nested() {
    let asked = std::process::Command::new("rustc").args(["--print", "sysroot"]).output().unwrap();
    assert!(asked.status.success());
    let dir = std::env::temp_dir().join("inner");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("subrosa.toml"), MANIFEST).unwrap();
    std::fs::write(dir.join("build.rs"), "fn main() {\n    println!(\"cargo::rustc-env=RUN=one\");\n}\n").unwrap();
    std::fs::write(dir.join("src/lib.rs"), "pub const RUN: &str = concat!(env!(\"RUN\"), env!(\"INNER_RUN\"));\n").unwrap();
    let store = std::env::temp_dir().join("store");
    let built = std::process::Command::new(SR)
        .arg("--set")
        .arg(format!("store={}", store.display()))
        .args(ARGS)
        .arg("build")
        .env("INNER_RUN", "two")
        .current_dir(&dir)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success() && stderr.ends_with("  3 units compiled\n"), "{stderr}");
}
"#;

/// Contract (the promise of v0.1 "No slower in a daily workflow"): a run of `sr test` with no change
/// starts no process for a case that starts `sr` or `rustc`. The nested subrosa traces its build under a trace of its
/// own, then gives the tracer of the case what each of its runs did (`sr_observe`), which closes the gap of each run. Its
/// detached helpers, such as its admission custody, leave the run of the case. Catches a gap that no nested subrosa
/// closes, a helper that outlives the case inside its trace, and a nested build whose observations the case misses.
/// The compiler first asks for INNER_RUN. A discarded attempt that gives the caller no trace prevents reuse.
/// Catches also a nightly `rustc` that reads the time of day at its start, because the case got no `RUSTC_ICE`.
/// The first run traces the case. The second reuses its clean pass and reports its origin.
#[test]
fn a_case_that_runs_a_nested_build_stands_for_its_run() {
    let pin = pinned::channel();
    let mut args = Vec::new();
    for (key, value) in pinned::keys(pin, pinned::sysroot()) {
        args.extend(["--set".to_owned(), format!("{key}={value}")]);
    }
    let manifest = format!("[package]\nname = \"inner\"\n\n[toolchain]\nchannel = \"{pin}\"\n");
    let sr = crate::support::executable();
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

/// Contract: in the JUnit report, a reused pass has the time of the run that passed. CI services split tests by that
/// time, and the next change can run the test again. Catches a reused pass with no time or with the time of its check,
/// which a service takes for a test that costs nothing. Oracle: the report of the first run, where `sleeps` takes at
/// least 0.1 s.
#[test]
fn a_reused_pass_has_the_time_of_its_run_in_the_junit_report() {
    let sleeps = "#[test]\nfn passes() {}\n\n#[test]\nfn sleeps() {\n    \
                  std::thread::sleep(std::time::Duration::from_millis(100));\n}\n";
    let scratch = reuse_cases("test-junit-reuse", sleeps);
    age(&scratch.0);
    let run = || {
        let ran = scratch.sr(&["test", "-p", "util", "--junit", "report.xml"]);
        assert_eq!(ran.status.code(), Some(0));
        let report = fs::read_to_string(scratch.0.join("report.xml")).unwrap();
        let times: Vec<f64> = (report.split("<testcase ").skip(1))
            .map(|case| case.split('"').nth(5).unwrap().parse().unwrap())
            .collect();
        (times, report.matches("sr.reused").count())
    };
    let (times, reused) = run();
    assert_eq!((times.len(), times[1] >= 0.1, reused), (2, true, 0), "{times:?}");
    assert_eq!(run(), (times, 2));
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
/// doctest that starts `rustdoc --test` on each run, a reused ignored doctest, a failure that loses its seed,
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
    // A name selector needs both rustdoc lists once. A new doctest must invalidate the list of its library.
    let selected = || run(&["test:custom"]);
    let (code, listed, _, _) = selected();
    assert_eq!((code, rustdoc()), (Some(0), 2));
    let (code, repeated, _, _) = selected();
    assert_eq!((code, repeated, rustdoc()), (Some(0), listed, 0));
    scratch.write(
        "bare/src/lib.rs",
        "/// ```ignore\n/// two()\n/// ```\npub fn two() {}\n",
    );
    let (code, new, _, _) = selected();
    assert_eq!((code, rustdoc()), (Some(0), 1));
    assert!(new.iter().any(|line| line.contains("two (line 1) filtered")), "{new:?}");
    scratch.write(
        "bare/src/lib.rs",
        "//! A library with no doctest.\n\npub fn two() -> u32 {\n    2\n}\n",
    );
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
/// The linker of Apple also looks below its SDK for a file with the path of each temporary binary. Catches such a path
/// used as an input, which leaves each verification without a match.
/// rustdoc gives the examples that a macro writes one name. Each of them counts, and a failure of one is a failure of
/// each, because nothing tells them apart. Catches a repeated name that hides the outcome of each other example, or that
/// stops the reuse. Oracle: the lines that rustdoc prints for this source.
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
    let library = |bad: &str| {
        let text = r#"pub struct Number;

macro_rules! formats {
    ($($format:ident),*) => {
        $(
            /// ```
            #[doc = concat!("assert_ne!(\"", stringify!($format), "\", \"@BAD@\");")]
            /// ```
            impl std::fmt::$format for Number {
                fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    Ok(())
                }
            }
        )*
    };
}

formats!(Binary, Octal);

/// ```ignore
/// unknown
/// ```
pub fn ignored() {}

/// ```
/// assert_eq!(util::one(), 1);
/// ```
pub fn one() -> u32 {
    1
}
"#;
        scratch.write("util/src/lib.rs", &text.replace("@BAD@", bad));
    };
    library("none");
    age(&scratch.0);
    // The exit code, and each case as `<name> <outcome>`, then `reused` for a pass from this machine, or `matched`.
    let run = |args: &[&str]| -> (Option<i32>, Vec<String>) {
        let output = scratch.sr(&[&["--format", "json", "test", "-p", "util"], args].concat());
        let stdout = String::from_utf8(output.stdout).unwrap();
        let cases = (records(&stdout, "case").into_iter().map(Json::parse))
            .map(|case| {
                let mut line = format!("{} {}", case.get("name").text(), case.get("outcome").text());
                if *case.get("reused") != Json::Null {
                    assert_eq!(case.get("reused").get("origin").text(), "this machine", "{stdout}");
                    line.push_str(" reused");
                }
                if case.get("reuse").get("verification").text() == "matched" {
                    line.push_str(" matched");
                }
                line
            })
            .collect();
        (output.status.code(), cases)
    };
    let source = std::path::PathBuf::from("util").join("src").join("lib.rs");
    let cases = |number: &str, one: &str| {
        let ends = [
            ("Number (line 6)", number),
            ("Number (line 6)", number),
            ("ignored (line 20)", "ignored"),
            ("one (line 25)", one),
        ];
        ends.map(|(name, end)| format!("{} - {name} {end}", source.display()))
            .to_vec()
    };
    assert_eq!(run(&[]), (Some(0), cases("passed", "passed")));
    assert_eq!(run(&[]), (Some(0), cases("passed reused", "passed reused")));
    let verified = cases("passed matched", "passed matched");
    assert_eq!(run(&["--verify-reuse"]), (Some(0), verified));
    library("Octal");
    assert_eq!(run(&[]), (Some(1), cases("failed", "passed")));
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
fn unconnected() {
    let server = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let client = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    client.send_to(b"x", server.local_addr().unwrap()).unwrap();
    let (_, from) = server.recv_from(&mut [0]).unwrap();
    server.send_to(b"y", from).unwrap();
    assert_eq!(client.recv_from(&mut [0]).unwrap().0, 1);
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
/// two ends are in the trace, a pair of connected UDP sockets, a pair of UDP sockets that name their peer in each call
/// (Unix), and a Unix stream socket whose peer is the process of the case each stay inside. Catches a socket of loopback
/// taken as one that reaches past the tree, which runs each such case again on each run. The first run traces each case.
/// The next reuses each clean pass.
#[test]
fn a_case_that_serves_and_connects_inside_its_tree_is_reused() {
    let scratch = reuse_cases("test-served", SERVED);
    age(&scratch.0);
    let cases: &[&str] = if cfg!(unix) {
        &["tcp", "udp", "unconnected", "unix"]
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
    assert_eq!(explain(&scratch, "connects").get("result").text(), "external-socket");
}

/// Contract: `--verify-reuse` of `sr build`, `sr check` and `sr test --no-run` runs each reused compile and build script
/// again beside its saved result, and equal results match. That holds for a library, a program, a proc macro and a
/// build script, and in a second worktree, whose results came from the first. The next build still reuses each saved
/// result. A unit with no saved record stays unverified, and it fails nothing. Catches a name of the output directory
/// or of a compiler session that counts as a difference, a reused unit that the answer leaves out, a second run that
/// replaces a saved result, and a missing record that reads as a match. Oracle: the units of the fixture, by hand. On
/// Windows a PDB names the root of its worktree, so a linked file stays unverified in the second one.
/// A second run must preserve each output link. It used to leave a link to its private slot.
/// The Linux profile disables debug information, so neither run needs a link.
#[test]
fn a_second_run_of_each_reused_unit_matches_its_saved_result() {
    let scratch = Scratch::new("verify-build");
    scratch.root(&["util", "mac", "app"], "");
    scratch.repeatable();
    let files = [
        (
            "mac/subrosa.toml",
            "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
        ),
        (
            "mac/src/lib.rs",
            "#[proc_macro]\npub fn one(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \"1\".parse().unwrap()\n}\n",
        ),
        (
            "app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\nmac = true\nutil = true\n",
        ),
        (
            "app/src/main.rs",
            "fn main() {\n    println!(\"{} {}\", util::greet(), mac::one!());\n}\n",
        ),
        ("util/subrosa.toml", "[package]\nname = \"util\"\n"),
        ("util/value.txt", "hi"),
        (
            "util/build.rs",
            "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    std::fs::copy(\"value.txt\", \
             format!(\"{out}/value.txt\")).unwrap();\n}\n",
        ),
        (
            "util/src/lib.rs",
            "pub fn greet() -> &'static str {\n    include_str!(concat!(env!(\"OUT_DIR\"), \"/value.txt\"))\n}\n",
        ),
    ];
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    for (file, text) in files {
        scratch.write(file, text);
        scratch.write(&format!("second/{file}"), text);
    }
    scratch.write("second/subrosa.toml", &root);
    // The store is beside both worktrees. rustc maps the root away in the names of files, and its crate hash takes in
    // these names. So `util` has another hash in the second worktree when the store is below the first root.
    let store = scratch.0.parent().unwrap().join("beside");
    let option = format!("store={}", store.display());
    let run = |dir: &str, args: &[&str]| {
        let mut command = scratch.command(&[&["--set", &option][..], args].concat());
        let output = command.current_dir(scratch.0.join(dir)).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        output
    };
    // Each reused unit with what its second run shows, and the summary of a plain run after it.
    let verify = |dir: &str, args: &[&str]| -> (Vec<String>, String) {
        let output = run(dir, &[args, &["--verify-reuse", "--format", "json"]].concat());
        let output = String::from_utf8(output.stdout).unwrap();
        let units = records(&output, "verified").into_iter().map(|line| {
            let unit = Json::parse(line);
            let run = if *unit.get("run") == Json::Bool(true) {
                "run of "
            } else {
                ""
            };
            format!("{run}{} {}", unit.get("crate").text(), unit.get("outcome").text())
        });
        let mut units: Vec<_> = units.collect();
        units.sort();
        (units, super::summary(&run(dir, args)))
    };
    let built = |linked: &str, other: &str| {
        let linked = ["app", "build-script-build", "mac"].map(|krate| format!("{krate} {linked}"));
        let other = ["run of build-script-build", "util"].map(|unit| format!("{unit} {other}"));
        [linked.as_slice(), &other].concat()
    };
    let reused = "profile=dev · 0 compiled, 5 reused\n".to_owned();
    fs::create_dir_all(scratch.0.join("target")).unwrap();
    run("", &["build"]);
    let links = || {
        let dir = scratch.0.join("target/.subrosa/links");
        if cfg!(target_os = "linux") {
            assert_eq!(
                fs::symlink_metadata(dir).unwrap_err().kind(),
                std::io::ErrorKind::NotFound
            );
            return Vec::new();
        }
        let [store]: [_; 1] = super::entries(&dir).try_into().unwrap();
        let outputs = super::entries(&store);
        assert!(!outputs.is_empty());
        outputs
            .into_iter()
            .map(|path| (fs::read_link(&path).unwrap(), path))
            .collect()
    };
    let outputs = links();
    assert_eq!(verify("", &["build"]), (built("matched", "matched"), reused.clone()));
    assert_eq!(links(), outputs);
    // A build script runs once in each worktree, so its run in the second one is no reuse.
    let mut second = built(if cfg!(windows) { "unverified" } else { "matched" }, "matched");
    second.retain(|unit| !unit.starts_with("run of "));
    assert_eq!(verify("second", &["build"]), (second, reused.clone()));
    for args in [&["check"][..], &["test", "--no-run"]] {
        run("", args);
        let (units, _) = verify("", args);
        assert!(
            units.iter().all(|unit| unit.ends_with(" matched")),
            "{args:?}: {units:?}"
        );
        assert!(units.len() > 4, "{args:?}: {units:?}");
    }
    for entry in fs::read_dir(store).unwrap().flatten() {
        if entry.file_name().to_string_lossy().starts_with("results-v") {
            fs::remove_dir_all(entry.path()).unwrap();
        }
    }
    assert_eq!(verify("", &["build"]), (built("unverified", "unverified"), reused));
}

/// Contract: an edit of a comment is no difference in a second run. rustc keeps the metadata of the text before the edit,
/// which proves nothing about the library. The library is in another directory after the edit, with equal objects, so the
/// program stays as it was linked and matches. Catches a correct project that fails with SR5084 after such edits. Oracle:
/// the contract. A Windows linker writes the directory of the library into its PDB, so its program can be unverified.
#[test]
fn an_edit_of_a_comment_is_no_difference_in_a_second_run() {
    let scratch = Scratch::new("verify-comment");
    scratch.repeatable();
    for comment in ["", "// one\n", "// two\n", "// three\n// four\n"] {
        scratch.write(
            "util/src/lib.rs",
            &format!("pub fn greet() -> &'static str {{\n    \"hi\"\n}}\n{comment}"),
        );
        assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    }
    let verified = scratch.sr(&["build", "--verify-reuse", "--format", "json"]);
    let output = String::from_utf8(verified.stdout).unwrap();
    let mut units: Vec<_> = (records(&output, "verified").into_iter().map(Json::parse))
        .map(|unit| ["crate", "outcome"].map(|key| unit.get(key).text().to_owned()))
        .collect();
    units.sort();
    let program = match cfg!(windows) && units[0][1] == "unverified" {
        true => "unverified",
        false => "matched",
    };
    assert_eq!(units, [["app", program], ["util", "unverified"]]);
    assert!(
        output.contains(r#""reason":"rustc kept its metadata from an earlier text of `util/src/lib.rs`""#),
        "{output}"
    );
    assert_eq!(verified.status.code(), Some(0));
}

/// Contract: after an edit of a program that test crates take as a file, `sr test` compiles only the test crates whose
/// compile read the file: `holds` has its bytes, and a proc macro gave `asks` its size. The crate `starts` names the path
/// alone, so it keeps its compile, and its test runs again on the new program. The first text brings the first results
/// back, and a second worktree has a program of its own. Catches a compile of each test crate that declares the
/// program, and the worse defect, a test that holds, or starts, an old program. Oracle: `holds` and `asks` compare
/// what they took with the file at the path, and the program there prints the text of its own worktree.
#[test]
fn an_edit_of_a_helper_compiles_only_the_test_crates_that_read_it() {
    let scratch = Scratch::new("test-helper");
    scratch.root(&["util", "helper", "size"], "");
    let crates = ["starts", "holds", "asks"]
        .map(|name| format!("\n[crates.{name}]\nkind = \"test\"\npath = \"tests/{name}.rs\"\n"));
    let files = [
        ("helper/subrosa.toml", "[package]\nname = \"helper\"\n".to_owned()),
        (
            "helper/src/main.rs",
            "fn main() {\n    print!(\"{}\", include_str!(\"../text\"));\n}\n".to_owned(),
        ),
        (
            "size/subrosa.toml",
            "[package]\nname = \"size\"\n\n[crates.size]\nkind = \"proc-macro\"\n".to_owned(),
        ),
        (
            "size/src/lib.rs",
            "#[proc_macro]\npub fn size(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
             let helper = std::env::var(\"CARGO_BIN_FILE_HELPER\").unwrap();\n    \
             std::fs::metadata(helper).unwrap().len().to_string().parse().unwrap()\n}\n"
                .to_owned(),
        ),
        (
            "util/subrosa.toml",
            format!(
                "[package]\nname = \"util\"\n\n[test-deps]\nhelper = {{ artifact = \"bin\" }}\nsize = true\n{}",
                crates.concat()
            ),
        ),
        (
            "util/tests/starts.rs",
            "#[test]\nfn starts() {\n    let helper = std::process::Command::new(env!(\"CARGO_BIN_FILE_HELPER\"));\n    \
             assert!({ helper }.output().unwrap().status.success());\n}\n"
                .to_owned(),
        ),
        (
            "util/tests/holds.rs",
            "#[test]\n#[cfg(debug_assertions)]\nfn holds() {\n    let path = env!(\"CARGO_BIN_FILE_HELPER\");\n    \
             assert!(include_bytes!(env!(\"CARGO_BIN_FILE_HELPER\"))[..] == std::fs::read(path).unwrap());\n}\n"
                .to_owned(),
        ),
        (
            "util/tests/asks.rs",
            "#[test]\nfn asks() {\n    let path = env!(\"CARGO_BIN_FILE_HELPER\");\n    \
             assert_eq!(std::fs::metadata(path).unwrap().len(), size::size!());\n}\n"
                .to_owned(),
        ),
    ];
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    for (file, text) in &files {
        scratch.write(file, text);
        scratch.write(&format!("second/{file}"), text);
    }
    scratch.write("second/subrosa.toml", &root);
    scratch.write("second/util/src/lib.rs", "pub fn greet() {}\n");
    // The compiles and the test cases that ran for the text `text` in the worktree `dir`.
    let test = |dir: &str, text: &str, more: &[&str]| -> (u64, Vec<String>) {
        scratch.write(&format!("{dir}/helper/text"), text);
        let mut command = scratch.command(&[&["--format", "json", "test"][..], more].concat());
        let output = command.current_dir(scratch.0.join(dir)).output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            output.status.success(),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let ran = (records(&stdout, "case").into_iter().map(Json::parse))
            .filter(|case| *case.get("reused") == Json::Null)
            .map(|case| case.get("name").text().to_owned());
        let mut ran: Vec<_> = ran.collect();
        ran.sort();
        let helper = format!("helper{}", std::env::consts::EXE_SUFFIX);
        let deps = fs::read_dir(scratch.0.join(dir).join("target/debug/deps")).unwrap();
        let placed = deps
            .map(|entry| entry.unwrap().path().join(&helper))
            .find(|path| path.is_file())
            .unwrap();
        let printed = std::process::Command::new(placed).output().unwrap().stdout;
        assert!(printed == text.as_bytes(), "{}", String::from_utf8_lossy(&printed));
        let build = Json::parse(records(&stdout, "build")[0]);
        let Json::Number(compiled) = *build.get("compiled") else {
            panic!("{stdout}")
        };
        (compiled, ran)
    };
    let (first, second) = ("one", "two".repeat(100_000));
    test(".", first, &[]);
    assert_eq!(test(".", first, &[]), (0, Vec::new()));
    // The program, its unit tests, `holds` and `asks` compile.
    let all = ["asks", "holds", "starts"].map(str::to_owned).to_vec();
    assert_eq!(test(".", &second, &[]), (4, all.clone()));
    test("second", "three", &[]);
    // A verification runs each reused case again, so each one meets the program that came back.
    assert_eq!(test(".", first, &["--verify-reuse"]), (0, all));
}

/// Contract: a test that asks only for the size of a program of its package (`CARGO_BIN_EXE_<name>`) runs again after an
/// edit of the program. An unchanged program keeps the pass, also in a fresh `target/`. Catches a pass of the old program
/// that stands for a program over the limit of the test, and a pass that ends with each new placement. Oracle: the limit
/// is 8 MB, and the edit puts 8 MB into the program.
#[test]
fn a_test_of_the_size_of_a_program_runs_again_after_an_edit() {
    let case = "#[test]\nfn small() {\n    let program = std::fs::metadata(env!(\"CARGO_BIN_EXE_tool\")).unwrap();\n    \
                assert!(program.len() < 8_000_000);\n}\n";
    let scratch = reuse_cases("test-size", case);
    let manifest = fs::read_to_string(scratch.0.join("util/subrosa.toml")).unwrap();
    let tool = "[crates.tool]\nkind = \"bin\"\npath = \"tool.rs\"\n";
    scratch.write("util/subrosa.toml", &format!("{manifest}\n{tool}"));
    scratch.write(
        "util/tool.rs",
        "fn main() {\n    std::hint::black_box(include_bytes!(\"data\"));\n}\n",
    );
    scratch.write("util/data", "");
    let run = |reused: bool| vec![("small".to_owned(), reused)];
    assert_eq!(reuses(&scratch, &[]), [run(false), run(true)]);
    fs::remove_dir_all(scratch.0.join("target")).unwrap();
    assert_eq!(reuses(&scratch, &[]), [run(true), run(true)]);
    scratch.write("util/data", &"x".repeat(8_000_000));
    assert_eq!(scratch.sr(&["test", "-p", "util"]).status.code(), Some(1));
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

    /// The build script of [`a_second_run_that_differs_revokes_the_saved_result`]: it writes the answer of the server. It
    /// fails for the answer `c`, and a signal ends it for the answer `d`.
    const WRITES: &str = r#"
fn main() {
    println!("cargo::rerun-if-env-changed=ANSWER_PORT\ncargo::rerun-if-env-changed=ROUND");
    let answer = answer();
    assert_ne!(&answer, b"c", "the server is busy");
    if &answer == b"d" {
        std::process::abort();
    }
    let out = std::env::var("OUT_DIR").unwrap();
    std::fs::write(format!("{out}/answer"), [b"is ", &answer[..]].concat()).unwrap();
    println!("cargo::rustc-env=ANSWER={}", answer[0]);
}
"#;

    /// The macro of [`a_second_run_that_differs_revokes_the_saved_result`]: it fails for each answer but `a`.
    const EXPANDS: &str = r#"
#[proc_macro]
pub fn asks(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    assert_eq!(&answer(), b"a", "the server is busy");
    proc_macro::TokenStream::new()
}
"#;

    /// SR5084 preserves both directories and revokes reuse even in a checkout with a warm result. A signal
    /// leaves the result unverified. The server changes its answer through calls that the tracer cannot see.
    /// A new compile or build script must fail on the same answer that contradicted the saved pass.
    #[test]
    fn a_second_run_that_differs_revokes_the_saved_result() {
        let scratch = Scratch::new("verify-differs");
        scratch.repeatable();
        scratch.write("util/build.rs", &format!("{UNSEEN}{WRITES}"));
        let (port, answers) = serve();
        let answer = |given: &[u8]| *answers.lock().unwrap() = given.to_vec();
        // The exit code, the counts, and the first error or unverified unit.
        let build = |scratch: &Scratch, dir: &std::path::Path, args: &[&str]| {
            let mut command = scratch.command(&[&["--format", "json", "build"][..], args].concat());
            let output = command
                .current_dir(dir)
                .env("ANSWER_PORT", &port)
                .env("ROUND", "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8(output.stdout).unwrap();
            let one = |kind: &str| records(&stdout, kind).first().map(|line| Json::parse(line));
            let unverified = (records(&stdout, "verified").into_iter().map(Json::parse))
                .find(|unit| unit.get("outcome").text() == "unverified");
            let counts = one("verification").map(|counts| {
                ["matched", "differed", "unverified"].map(|key| match counts.get(key) {
                    Json::Number(count) => *count,
                    other => panic!("{key}: {other:?}"),
                })
            });
            (output.status.code(), counts, one("diagnostic").or(unverified))
        };
        let verify = &["--verify-reuse"][..];
        assert_eq!(build(&scratch, &scratch.0, &[]), (Some(0), None, None));
        answer(b"b");
        assert_eq!(build(&scratch, &scratch.0, &[]), (Some(0), None, None));
        let (code, counts, error) = build(&scratch, &scratch.0, verify);
        assert_eq!((code, counts), (Some(1), Some([3, 1, 0])), "{error:?}");
        let error = error.unwrap();
        let message = "a second run of the build script of `util` gave another result";
        assert_eq!(
            (error.get("code").text(), error.get("message").text()),
            ("SR5084", message)
        );
        let notes = error.get("notes").texts();
        let (file, place) = notes[0].split_once("` differs at ").unwrap();
        let file = file.trim_start_matches('`');
        assert!(file.ends_with("/out/answer"), "{file}");
        assert_eq!(
            [place, notes[1]],
            ["byte 3", "the directives of the build script differ"]
        );
        let written = notes[2..].iter().map(|note| {
            let dir = note.split('`').nth(1).unwrap();
            (
                note.split_once(" result").unwrap().0,
                fs::read_to_string(format!("{dir}/{file}")).unwrap(),
            )
        });
        let texts = [("the saved", "is a".to_owned()), ("the second", "is b".to_owned())];
        assert_eq!(written.collect::<Vec<_>>(), texts);
        answer(b"c");
        assert_eq!(build(&scratch, &scratch.0, &[]).0, Some(1));
        answer(b"a");
        assert_eq!(build(&scratch, &scratch.0, &[]), (Some(0), None, None));
        answer(b"c");
        let (code, counts, error) = build(&scratch, &scratch.0, verify);
        assert_eq!((code, counts), (Some(1), Some([3, 1, 0])), "{error:?}");
        let error = error.unwrap();
        let first = error.get("notes").texts()[0].to_owned();
        assert!(
            error.get("code").text() == "SR5084" && first.starts_with("the second run failed: "),
            "{first}"
        );
        assert_eq!(build(&scratch, &scratch.0, &[]).0, Some(1));
        answer(b"a");
        assert_eq!(build(&scratch, &scratch.0, &[]), (Some(0), None, None));
        answer(b"d");
        let (code, counts, unit) = build(&scratch, &scratch.0, verify);
        assert_eq!((code, counts), (Some(0), Some([3, 0, 1])), "{unit:?}");
        let reason = "its second run did not finish: signal 6 ended it";
        assert_eq!(unit.unwrap().get("reason").text(), reason);
        answer(b"a");
        assert_eq!(build(&scratch, &scratch.0, verify), (Some(0), Some([4, 0, 0]), None));

        let scratch = Scratch::new("verify-macro");
        let given = format!("\n[env]\nANSWER_PORT = \"{port}\"\nROUND = \"1\"\n");
        scratch.root(&["mac", "util"], &given);
        scratch.repeatable();
        let mac = "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n";
        let [first, other] = super::checkouts(
            &scratch,
            &[
                (
                    "subrosa.toml",
                    &fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap(),
                ),
                ("mac/subrosa.toml", mac),
                ("mac/src/lib.rs", &format!("{UNSEEN}{EXPANDS}")),
                (
                    "util/subrosa.toml",
                    "[package]\nname = \"util\"\n\n[deps]\nmac = true\n",
                ),
                ("util/src/lib.rs", "mac::asks!();\n"),
            ],
        );
        assert_eq!(build(&scratch, &first, &[]), (Some(0), None, None));
        answer(b"b");
        // A fresh compile now fails. Only the shared publication can make this checkout succeed.
        assert_eq!(build(&scratch, &other, &[]), (Some(0), None, None));
        let (code, counts, error) = build(&scratch, &first, verify);
        assert_eq!((code, counts), (Some(1), Some([1, 1, 0])), "{error:?}");
        let error = error.unwrap();
        let notes = error.get("notes").texts();
        assert_eq!(notes[0], "the second run failed: proc macro panicked");
        let dirs = notes[1..].iter().map(|note| {
            let (which, dir) = note.split_once(" result is in `").unwrap();
            (which, std::path::Path::new(dir.trim_end_matches('`')).is_dir())
        });
        assert_eq!(dirs.collect::<Vec<_>>(), [("the saved", true), ("the second", true)]);
        assert_eq!(build(&scratch, &other, &[]).0, Some(1));
        answer(b"a");
        assert_eq!(build(&scratch, &first, &[]), (Some(0), None, None));
        assert_eq!(build(&scratch, &first, verify), (Some(0), Some([2, 0, 0]), None));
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

/// The cases of [`a_lookup_keeps_its_pass_when_the_directory_gains_an_entry`]: one finds a directory, and the other finds
/// no file there. Each then makes and removes another entry of the directory through a link below the store.
#[cfg(unix)]
const LOOKUP_CASES: &str = r#"const DIR: &str = env!("CARGO_MANIFEST_DIR");

fn change(name: &str) {
    let alias = std::path::Path::new(DIR).parent().unwrap().join("store").join(name);
    std::os::unix::fs::symlink(DIR, &alias).unwrap();
    std::fs::write(alias.join(name), "").unwrap();
    std::fs::remove_file(alias.join(name)).unwrap();
    std::fs::remove_file(&alias).unwrap();
}

#[test]
fn finds_the_directory() {
    std::fs::canonicalize(DIR).unwrap();
    change("one");
}

#[test]
fn finds_no_entry() {
    assert!(!std::path::Path::new(DIR).join("absent").exists());
    change("two");
}
"#;

/// Contract (the reuse of a test case): a lookup of a directory, or of a path that is absent from it, reads no other
/// entry. So the case keeps its pass while the directory gains and loses other entries, as `/tmp` and
/// `target/debug/deps` do while a case runs. The case changes its directory through a link below the store, which the
/// tracer does not record, as a process outside the run does. Catches a pass that the time of the directory refuses,
/// which never lets the case be reused beside another process. The first run records each clean pass. The second
/// reuses it.
#[cfg(unix)]
#[test]
fn a_lookup_keeps_its_pass_when_the_directory_gains_an_entry() {
    let scratch = reuse_cases("test-reuse-lookup", LOOKUP_CASES);
    age(&scratch.0);
    for reused in [false, true] {
        let ran = scratch.sr(&["--format", "json", "test", "-p", "util"]);
        let stdout = String::from_utf8(ran.stdout).unwrap();
        let cases: Vec<(String, bool)> = (records(&stdout, "case").into_iter().map(Json::parse))
            .map(|case| (case.get("outcome").text().to_owned(), *case.get("reused") != Json::Null))
            .collect();
        assert_eq!(
            (ran.status.code(), cases),
            (Some(0), vec![("passed".to_owned(), reused); 2]),
            "{stdout}"
        );
    }
}

/// Contract (the trace of a program): a program can go back to a directory that it removed, as `rm -r` does for a script
/// that removes its own directory, and its pass stays reusable. Catches a tracer that asks the C library of macOS where
/// it is: the library searches with calls that the tracer takes the place of, and each asks again until the stack
/// overflows. Oracle: the case passes under Cargo.
#[cfg(unix)]
#[test]
fn a_case_goes_back_to_a_directory_that_is_gone() {
    let scratch = reuse_cases(
        "test-reuse-removed",
        r#"
unsafe extern "C" {
    fn fchdir(dir: i32) -> i32;
}

#[test]
fn goes_back() {
    use std::{env, fs, os::fd::AsRawFd};
    let path = env::temp_dir().join("gone");
    fs::create_dir(&path).unwrap();
    let dir = fs::File::open(&path).unwrap();
    fs::remove_dir(&path).unwrap();
    // SAFETY: the descriptor is open.
    assert_eq!(unsafe { fchdir(dir.as_raw_fd()) }, 0);
    env::set_current_dir("/").unwrap();
}
"#,
    );
    age(&scratch.0);
    let expected = |reused| vec![("goes_back".to_owned(), reused)];
    assert_eq!(reuses(&scratch, &[]), [expected(false), expected(true)]);
}

/// The cases of [`a_case_runs_again_after_a_change_of_a_link_or_of_a_right`]. Each asks about `link`, which leads to `a`,
/// or about the rights of `tool`, and passes only before the change. The time of `a/same` is 10^9 s after the Unix epoch.
const LINK_CASES: &str = r#"use std::{env, fs, path::{Path, PathBuf}, process::Command, time::{Duration, UNIX_EPOCH}};

#[cfg(unix)]
unsafe extern "C" {
    fn access(path: *const std::ffi::c_char, right: i32) -> i32;
    fn openat(dir: i32, path: *const std::ffi::c_char, flags: i32, ...) -> i32;
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandleEx(file: *mut std::ffi::c_void, class: i32, info: *mut u64, len: u32) -> i32;
}

fn at(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(name)
}

/// What Windows gives for `class` of the open file `link/same`.
#[cfg(windows)]
fn asked(class: i32) -> [u64; 128] {
    use std::os::windows::io::AsRawHandle;
    let (file, mut info) = (fs::File::open(at("link/same")).unwrap(), [0; 128]);
    // SAFETY: the handle is open, and the buffer holds 1024 bytes.
    assert_ne!(unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), class, info.as_mut_ptr(), 1024) }, 0);
    info
}

/// `FileBasicInfo` holds the write time, in units of 100 ns since 1601.
#[cfg(windows)]
#[test]
fn asks_fields() {
    assert_eq!(asked(0)[2], 126_444_736_000_000_000);
}

/// `FileNameInfo` holds the real path after its length.
#[cfg(windows)]
#[test]
fn asks_name() {
    let units: Vec<u16> = asked(2).iter().flat_map(|word| [0, 16, 32, 48].map(|bit| (word >> bit) as u16)).collect();
    assert!(String::from_utf16(&units[2..2 + units[0] as usize / 2]).unwrap().ends_with(r"\a\same"));
}

#[test]
fn asks_time() {
    let file = fs::File::open(at("link/same")).unwrap().try_clone().unwrap();
    assert_eq!(file.metadata().unwrap().modified().unwrap(), UNIX_EPOCH + Duration::from_secs(1_000_000_000));
}

#[cfg(unix)]
#[test]
fn checks_right() {
    let tool = std::ffi::CString::new(at("tool").to_str().unwrap()).unwrap();
    // SAFETY: the name ends with a NUL byte.
    assert_eq!(unsafe { access(tool.as_ptr(), 1) }, 0);
}

#[test]
fn enters_link() {
    env::set_current_dir(at("link")).unwrap();
    assert_eq!(fs::read("name").unwrap(), b"a\n");
}

#[cfg(unix)]
#[test]
fn opens_link() {
    use std::{io::Read, os::fd::{AsRawFd, FromRawFd}};
    let dir = fs::File::open(at("link")).unwrap();
    // SAFETY: the name ends with a NUL byte, and the file owns its new descriptor.
    let mut file = unsafe { fs::File::from_raw_fd(openat(dir.as_raw_fd(), c"name".as_ptr(), 0)) };
    let mut text = String::new();
    file.read_to_string(&mut text).unwrap();
    assert_eq!(text, "a\n");
}

#[test]
fn reads_link() {
    assert!(fs::read_link(at("link")).unwrap().ends_with("a"));
}

#[test]
fn resolves_link() {
    assert!(fs::canonicalize(at("link/same")).unwrap().ends_with("a/same"));
}

#[test]
fn starts_in_link() {
    if env::var_os("CHILD").is_some() {
        return assert_eq!(fs::read("name").unwrap(), b"a\n");
    }
    let mut child = Command::new(env::current_exe().unwrap());
    child.args(["--exact", "starts_in_link"]).env("CHILD", "yes").current_dir(at("link"));
    assert!(child.output().unwrap().status.success());
}

#[test]
fn starts_tool() {
    let tool = if cfg!(windows) { "link/tool.exe" } else { "tool" };
    assert!(Command::new(at(tool)).output().unwrap().status.success());
}
"#;

/// Contract (the reuse of a test case): the text of a link, the place where a path leads, and a right that the host gives
/// are inputs of a case. `link` first leads to `a`, then to `b`, which has the same names, and `tool` loses its right to
/// execute. Catches a stale pass: a case that enters `link`, or asks for a field of a file that it opened there, names
/// the file by its real path, and the event of a lookup said only that its path is there, so no input of the case
/// changed. Oracle: each case asserts the state before the change, so it must fail after it. On Linux, the same cases run
/// as static programs too, whose calls `sr` supervises. Windows has no right to execute, so `link` leads to the tool.
#[test]
fn a_case_runs_again_after_a_change_of_a_link_or_of_a_right() {
    for (supervised, scratch) in traced_cases("test-reuse-links", LINK_CASES) {
        for dir in ["a", "b"] {
            scratch.write(&format!("util/{dir}/name"), &format!("{dir}\n"));
            scratch.write(&format!("util/{dir}/same"), "");
        }
        let [a, b, link, tool] = ["a", "b", "link", "tool"].map(|name| scratch.0.join("util").join(name));
        let right = |mode: u32| {
            #[cfg(unix)]
            fs::set_permissions(&tool, std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap();
            #[cfg(windows)]
            let _ = (&tool, mode);
        };
        scratch.write("util/tool", "#!/bin/sh\n");
        right(0o755);
        if let Some(system) = std::env::var_os("SystemRoot") {
            fs::copy(Path::new(&system).join("System32/hostname.exe"), a.join("tool.exe")).unwrap();
            scratch.write("util/b/tool.exe", "");
        }
        link_dir(&a, &link);
        age(&scratch.0);
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        (fs::File::options()
            .write(true)
            .open(a.join("same"))
            .unwrap()
            .set_modified(time))
        .unwrap();
        let (windows, unix): (&[&str], &[&str]) = (&["asks_fields", "asks_name"], &["checks_right", "opens_link"]);
        let mut cases = [
            "asks_time",
            "enters_link",
            "reads_link",
            "resolves_link",
            "starts_in_link",
            "starts_tool",
        ]
        .to_vec();
        cases.extend(if cfg!(windows) { windows } else { unix });
        cases.sort_unstable();
        // On macOS, the tracer sees nothing of the protected `/bin/sh`, so `starts_tool` always runs.
        let known = |name| cfg!(not(target_os = "macos")) || name != "starts_tool";
        let run = |reused| Vec::from_iter(cases.iter().map(|&name| (name.to_owned(), reused && known(name))));
        assert_eq!(reuses(&scratch, &[]), [run(false), run(true)], "{supervised}");
        // A junction goes as a directory goes.
        (if cfg!(windows) {
            fs::remove_dir(&link)
        } else {
            fs::remove_file(&link)
        })
        .unwrap();
        link_dir(&b, &link);
        right(0o644);
        assert_eq!(failed(&scratch, &[]), cases, "{supervised}");
    }
}

/// The module of [`a_case_runs_again_after_a_change_of_an_extended_attribute`] that its cases and its build script share.
#[cfg(unix)]
const ATTRIBUTE: &str = r#"use std::ffi::{CStr, c_char, c_int, c_void};

// Linux has no two last arguments, and does not read their registers.
unsafe extern "C" {
    pub fn getxattr(path: *const c_char, name: *const c_char, value: *mut c_void, len: usize, at: u32, options: c_int)
        -> isize;
}

/// The file whose attributes change.
pub const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/data\0");

/// The text that `read` writes into a buffer, or `None` for an error.
pub fn text(read: impl FnOnce(*mut c_void, usize) -> isize) -> Option<String> {
    let mut buffer = [0; 256];
    let len = usize::try_from(read(buffer.as_mut_ptr().cast(), buffer.len())).ok()?;
    Some(String::from_utf8(buffer[..len].to_vec()).unwrap())
}

/// The value of the attribute `name` of `path`, which ends with a NUL byte.
pub fn value(path: &str, name: &CStr) -> Option<String> {
    text(|value, len| unsafe { getxattr(path.as_ptr().cast(), name.as_ptr(), value, len, 0, 0) })
}
"#;

/// The cases of [`a_case_runs_again_after_a_change_of_an_extended_attribute`]. `link` leads to `data`, and has no
/// attribute of its own. `own` has the attribute that `writes` gives it.
#[cfg(unix)]
const ATTRIBUTE_CASES: &str = r#"mod attribute;

use attribute::{DATA, getxattr, text, value};
use std::{ffi::{c_char, c_int, c_void}, fs::File, os::fd::AsRawFd, ptr::null_mut};

const LINK: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/link\0");
const OWN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/own\0");

unsafe extern "C" {
    #[cfg(target_os = "linux")]
    fn lgetxattr(path: *const c_char, name: *const c_char, value: *mut c_void, len: usize) -> isize;
    fn fgetxattr(file: c_int, name: *const c_char, value: *mut c_void, len: usize, at: u32, options: c_int) -> isize;
    fn listxattr(path: *const c_char, names: *mut c_void, len: usize, options: c_int) -> isize;
    fn setxattr(path: *const c_char, name: *const c_char, value: *const c_void, len: usize, at: u32, options: c_int)
        -> c_int;
}

#[test]
fn asks_link() {
    let (link, tag) = (LINK.as_ptr().cast(), c"user.tag".as_ptr());
    #[cfg(target_os = "macos")]
    let read = |value, len| unsafe { getxattr(link, tag, value, len, 0, 1) };
    #[cfg(target_os = "linux")]
    let read = |value, len| unsafe { lgetxattr(link, tag, value, len) };
    assert_eq!(text(read), None);
}

#[test]
fn lists() {
    let names = text(|names, len| unsafe { listxattr(DATA.as_ptr().cast(), names, len, 0) }).unwrap();
    assert!(!names.contains("user.new"), "{names}");
}

#[test]
fn measures() {
    let len = unsafe { getxattr(DATA.as_ptr().cast(), c"user.tag".as_ptr(), null_mut(), 0, 0, 0) };
    assert_eq!(len, 3);
}

#[test]
fn misses() {
    assert_eq!(value(DATA, c"user.new"), None);
}

#[test]
fn reads() {
    assert_eq!(value(DATA, c"user.tag").unwrap(), "one");
}

#[test]
fn reads_open_file() {
    let (file, tag) = (File::open(DATA.trim_end_matches('\0')).unwrap(), c"user.tag".as_ptr());
    let value = text(|value, len| unsafe { fgetxattr(file.as_raw_fd(), tag, value, len, 0, 0) });
    assert_eq!(value.unwrap(), "one");
}

#[test]
fn scripted() {
    assert_eq!(env!("SCRIPTED"), "one");
}

#[test]
fn writes() {
    let new = c"two";
    let set = unsafe { setxattr(OWN.as_ptr().cast(), c"user.tag".as_ptr(), new.as_ptr().cast(), 3, 0, 0) };
    assert_eq!((set, value(OWN, c"user.tag").as_deref()), (0, new.to_str().ok()));
}
"#;

/// Contract (the reuse of a test case and of a build script): the value of an extended attribute, its absence, and the
/// names of the attributes of a file are inputs of a run that asks for them, and an attribute that a run sets is a write.
/// Catches a stale pass: the trace had no event of these calls, and no other input shows an attribute, so each case kept
/// its pass after a change. Oracle: each case other than `asks_link` and `writes` asserts the state before the change,
/// so it must fail after it. `writes` must run each time, as each case that writes into the workspace. On Linux, the
/// same cases run as static programs too, whose calls `sr` supervises.
#[cfg(unix)]
#[test]
fn a_case_runs_again_after_a_change_of_an_extended_attribute() {
    for (supervised, scratch) in traced_cases("test-reuse-attributes", ATTRIBUTE_CASES) {
        scratch.write("util/attribute.rs", ATTRIBUTE);
        scratch.write(
            "util/build.rs",
            "mod attribute;\n\nfn main() {\n    let tag = attribute::value(attribute::DATA, c\"user.tag\").unwrap();\n    \
             println!(\"cargo::rustc-env=SCRIPTED={tag}\");\n}\n",
        );
        scratch.write("util/data", "");
        scratch.write("util/own", "");
        let data = scratch.0.join("util/data");
        std::os::unix::fs::symlink("data", scratch.0.join("util/link")).unwrap();
        tag(&data, c"user.tag", "one");
        tag(&scratch.0.join("util/own"), c"user.tag", "one");
        age(&scratch.0);
        let cases = [
            "asks_link",
            "lists",
            "measures",
            "misses",
            "reads",
            "reads_open_file",
            "scripted",
            "writes",
        ];
        let run = |reused| Vec::from_iter(cases.map(|name| (name.to_owned(), reused && name != "writes")));
        assert_eq!(reuses(&scratch, &[]), [run(false), run(true)], "{supervised}");
        tag(&data, c"user.tag", "two or more");
        tag(&data, c"user.new", "");
        assert_eq!(failed(&scratch, &[]), cases[1..7], "{supervised}");
    }
}

/// Contract (the reuse of a test case): a shared library that the loader maps for the program of a case is an input of
/// the case, and so is each place where the loader looks for it first. Catches a stale pass: the loader opens the library
/// before the tracer runs, so the trace had no event of it. A library that changed in its place, came into an earlier
/// directory, or moved with a link to its directory kept the pass. The link reads another copy, so no other input
/// changes. Oracle: the case asserts the value that the library gives before the change, so it must fail after it.
#[test]
fn a_case_runs_again_after_a_change_of_a_library_that_its_loader_maps() {
    let case = r#"unsafe extern "C" {
    safe fn value() -> i32;
}

#[test]
fn seven() {
    assert_eq!(value(), 7);
}
"#;
    let scratch = reuse_cases("test-reuse-loader", case);
    let (file, name) = match () {
        () if cfg!(windows) => ("value.dll", None),
        () if cfg!(target_os = "macos") => ("libvalue.so", Some("-Clink-arg=-Wl,-install_name,@rpath/libvalue.so")),
        () => ("libvalue.so", Some("-Clink-arg=-Wl,-soname,libvalue.so")),
    };
    let library = |dir: &str, value: i32| {
        let code = format!("#[unsafe(no_mangle)]\npub extern \"C\" fn value() -> i32 {{\n    {value}\n}}\n");
        scratch.write("value.rs", &code);
        let file = scratch.0.join(dir).join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut rustc = Command::new("rustc");
        rustc.args(["--edition=2024", "--crate-type=cdylib", "value.rs", "-o"]);
        let built = (rustc.arg(&file).args(name).current_dir(&scratch.0)).output().unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        file.into_os_string().into_string().unwrap()
    };
    // The loader of Windows searches `PATH`, and each other one searches the run path of the program.
    let dirs = ["first", "loaded"].map(|dir| scratch.0.join(dir));
    let path = std::env::var_os("PATH").unwrap();
    let path = std::env::join_paths(dirs.iter().cloned().chain(std::env::split_paths(&path))).unwrap();
    let env = [("PATH", path.to_str().unwrap())];
    let mut args = vec![library("linked", 7)];
    if cfg!(windows) {
        args[0].push_str(".lib");
    } else {
        args.extend(dirs.each_ref().map(|dir| format!("-Wl,-rpath,{}", dir.display())));
    }
    let print = "println!(\"cargo::rustc-link-arg-tests={arg}\")";
    let script = format!("fn main() {{\n    for arg in {args:?} {{\n        {print};\n    }}\n}}\n");
    scratch.write("util/build.rs", &script);
    // A package manager keeps such a link to the directory of the version in use.
    let install = |version: &str| {
        let (to, link) = (scratch.0.join(version), &dirs[1]);
        fs::create_dir(&to).unwrap();
        (fs::remove_file(link).or_else(|_| fs::remove_dir(link))).unwrap_or_default();
        link_dir(&to, link);
    };
    install("old");
    library("loaded", 7);
    age(&scratch.0);
    let run = |reused| vec![("seven".to_owned(), reused)];
    assert_eq!(reuses(&scratch, &env), [run(false), run(true)]);
    library("loaded", 9);
    assert_eq!(failed(&scratch, &env), ["seven"]);
    library("loaded", 7);
    assert!(failed(&scratch, &env).is_empty());
    // Windows searches the working directory of a case before `PATH`.
    for earlier in ["first", "util"].into_iter().take(if cfg!(windows) { 2 } else { 1 }) {
        let file = library(earlier, 9);
        assert_eq!(failed(&scratch, &env), ["seven"], "{earlier}");
        fs::remove_file(file).unwrap();
        assert!(failed(&scratch, &env).is_empty(), "{earlier}");
    }
    install("new");
    library("loaded", 9);
    assert_eq!(failed(&scratch, &env), ["seven"]);
}

/// The names of the cases that fail in the next run of `sr test` with the variables `env`.
fn failed(scratch: &Scratch, env: &[(&str, &str)]) -> Vec<String> {
    let mut command = scratch.command(&["--format", "json", "test", "-p", "util"]);
    let ran = command.envs(env.iter().copied()).output().unwrap();
    let stdout = String::from_utf8(ran.stdout).unwrap();
    let mut failed: Vec<String> = (records(&stdout, "case").into_iter().map(Json::parse))
        .filter(|case| case.get("outcome").text() == "failed")
        .map(|case| case.get("name").text().to_owned())
        .collect();
    failed.sort();
    failed
}

/// The module of [`a_case_runs_again_after_a_change_behind_a_link_of_its_run`] that its cases and its build script share.
const OWN_LINK: &str = r#"use std::{fs::File, io::{BufRead, BufReader}, path::{Path, PathBuf}};

/// A new link to `data` in the directory `dir`.
pub fn linked(dir: &Path) -> PathBuf {
    let (data, link) = (Path::new(env!("CARGO_MANIFEST_DIR")).join("data"), dir.join("link"));
    #[cfg(unix)]
    std::os::unix::fs::symlink(data, &link).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::junction_point(data, &link).unwrap();
    link
}

/// The first line of a file. It asks for no field of the file, whose reply names the real path.
pub fn line(path: PathBuf) -> String {
    BufReader::new(File::open(path).unwrap()).lines().next().unwrap().unwrap()
}
"#;

/// The cases of [`a_case_runs_again_after_a_change_behind_a_link_of_its_run`]. Each one other than `writes` passes only
/// before the change of its file in `data`.
const OWN_LINK_CASES: &str = r#"#![cfg_attr(windows, feature(junction_point))]
#[path = "link.rs"]
mod link;

use std::fs;

include!(concat!(env!("OUT_DIR"), "/link/generated.rs"));

fn data(name: &str) -> std::path::PathBuf {
    link::linked(&std::env::temp_dir()).join(name)
}

#[test]
fn finds() {
    assert!(!data("absent").exists());
}

#[test]
fn includes() {
    assert_eq!(GENERATED, "one");
}

#[test]
fn lists() {
    assert_eq!(fs::read_dir(data("")).unwrap().count(), 5);
}

#[test]
fn measures() {
    assert_eq!(fs::metadata(data("measured")).unwrap().len(), 3);
}

#[test]
fn reads() {
    assert_eq!(link::line(data("read")), "one");
}

#[test]
fn scripted() {
    assert_eq!(env!("SCRIPTED"), "one");
}

#[test]
fn writes() {
    fs::write(data("out/written"), "").unwrap();
}
"#;

/// Contract (the reuse of a test case, of a build script, and of a compile): a path that leads out of the temporary
/// directory or `OUT_DIR` through a link that the run made there is an input, or an effect, by its place outside. Catches
/// a trace that leaves out each path below those directories: the pass of a case that reads its fixture through such a
/// link stayed after an edit of the fixture, and a reused case did not write its file again. Oracle: each case asserts
/// the state before the change, so it must fail after it, and `writes` leaves its file in each run. On Linux, the same
/// cases run as static programs too, whose calls `sr` supervises.
#[test]
fn a_case_runs_again_after_a_change_behind_a_link_of_its_run() {
    for (supervised, scratch) in traced_cases("test-reuse-own-links", OWN_LINK_CASES) {
        scratch.write("util/link.rs", OWN_LINK);
        scratch.write(
            "util/build.rs",
            "#![cfg_attr(windows, feature(junction_point))]\nmod link;\n\nfn main() {\n    \
             let link = link::linked(std::env::var_os(\"OUT_DIR\").unwrap().as_ref());\n    \
             println!(\"cargo::rustc-env=SCRIPTED={}\", link::line(link.join(\"script\")));\n}\n",
        );
        let data = |name: &str, text: &str| scratch.write(&format!("util/data/{name}"), text);
        data("generated.rs", "const GENERATED: &str = \"one\";\n");
        for file in ["measured", "read", "script"] {
            data(file, "one");
        }
        let written = scratch.0.join("util/data/out/written");
        fs::create_dir(written.parent().unwrap()).unwrap();
        age(&scratch.0);
        let cases = ["finds", "includes", "lists", "measures", "reads", "scripted", "writes"];
        let run = |reused| Vec::from_iter(cases.map(|name| (name.to_owned(), reused && name != "writes")));
        assert_eq!(reuses(&scratch, &[]), [run(false), run(true)], "{supervised}");
        fs::remove_file(&written).unwrap();
        data("absent", "");
        data("generated.rs", "const GENERATED: &str = \"two\";\n");
        for file in ["measured", "read", "script"] {
            data(file, "two or more");
        }
        assert_eq!(failed(&scratch, &[]), cases[..6], "{supervised}");
        assert!(written.exists(), "{supervised}");
    }
}

/// The cases of [`a_directory_that_a_case_makes_and_removes_is_private`]. Each makes its directory in `made`, which is
/// there before the run. `climbs`, `links` and `moves` reach `input` from there.
#[cfg(unix)]
const MADE_CASES: &str = r#"use std::{env, fs::{self, File}, io::{BufRead, BufReader, Read}, path::{Path, PathBuf}};

fn made(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("made").join(name)
}

fn line(path: PathBuf) -> String {
    BufReader::new(File::open(path).unwrap()).lines().next().unwrap().unwrap()
}

fn cleaned(dir: &Path) {
    fs::create_dir_all(dir.join("in")).unwrap();
    fs::write(dir.join("one"), "text").unwrap();
    fs::rename(dir.join("one"), dir.join("in/two")).unwrap();
    let mut text = [0; 4];
    File::options().read(true).write(true).open(dir.join("in/two")).unwrap().read_exact(&mut text).unwrap();
    assert_eq!(text, *b"text");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cleans() {
    cleaned(&made("cleans"));
}

#[test]
fn climbs() {
    fs::create_dir(made("climbs")).unwrap();
    assert_eq!(line(made("climbs/../../input")), "one");
    fs::remove_dir(made("climbs")).unwrap();
}

#[test]
fn leaves() {
    fs::create_dir_all(made("leaves")).unwrap();
}

#[test]
fn links() {
    fs::create_dir(made("links")).unwrap();
    std::os::unix::fs::symlink("../..", made("links/up")).unwrap();
    assert_eq!(line(made("links/up/input")), "one");
    fs::remove_dir_all(made("links")).unwrap();
}

#[test]
fn moves() {
    let link = env::temp_dir().join("up");
    fs::create_dir(made("moves")).unwrap();
    std::os::unix::fs::symlink("../..", &link).unwrap();
    fs::rename(link, made("moves/up")).unwrap();
    assert_eq!(line(made("moves/up/input")), "one");
    fs::remove_dir_all(made("moves")).unwrap();
}

#[test]
fn replaces() {
    if made("replaces").exists() {
        fs::remove_dir_all(made("replaces")).unwrap();
    }
    cleaned(&made("replaces"));
}
"#;

/// Contract (the reuse of a test case): a directory that a case makes and removes outside its temporary directory is as
/// private as that directory, so the case keeps its pass. A directory that stays, and one that the case found and
/// removed, are effects, and a path that leads out of the directory is an input. Catches a case that runs each time for
/// its own scratch directory, and a stale pass of a case that reads its fixture through a link or `..` below that
/// directory. Oracle: each run finds the state that the fixture gives by hand. `replaces` finds the directory of an
/// earlier run in its first run only. After the edit of `input`, the cases that read it must fail, and `leaves` makes
/// its directory again.
#[cfg(unix)]
#[test]
fn a_directory_that_a_case_makes_and_removes_is_private() {
    let scratch = reuse_cases("test-reuse-made", MADE_CASES);
    scratch.write("util/input", "one");
    scratch.write("util/made/replaces/old", "");
    age(&scratch.0);
    let runs = [reuses(&scratch, &[]), reuses(&scratch, &[])].concat();
    let reused = |name: &str| Vec::from_iter(runs.iter().map(|run| run.contains(&(name.to_owned(), true))));
    assert_eq!(reused("cleans"), [false, true, true, true]);
    assert_eq!(reused("replaces"), [false, false, true, true]);
    assert_eq!(reused("leaves")[..2], [false, false]);
    scratch.write("util/input", "two");
    let left = scratch.0.join("util/made/leaves");
    fs::remove_dir(&left).unwrap();
    assert_eq!(failed(&scratch, &[]), ["climbs", "links", "moves"]);
    assert!(left.exists());
}

/// The cases of [`a_case_runs_again_after_a_change_of_what_its_write_found`]. Each one other than `counts` passes only
/// before the change of what is at its path. No case asks for that path in another way.
const WRITE_CASES: &str = r#"use std::{fs::{self, File}, io::{Read, Seek, Write}, path::{Path, PathBuf}};

fn at(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(name)
}

fn opened(name: &str) -> File {
    File::options().read(true).write(true).create(true).truncate(false).open(at(name)).unwrap()
}

#[test]
fn counts() {
    let (mut file, mut count) = (opened("count"), [0]);
    file.read_exact(&mut count).unwrap();
    file.rewind().unwrap();
    file.write_all(&[count[0] + 1]).unwrap();
}

#[test]
fn links_to_a_new_name() {
    fs::hard_link(at("source"), at("name")).unwrap_err();
}

#[test]
fn locks_an_empty_file() {
    let mut file = opened("lock");
    file.lock().unwrap();
    assert_eq!(file.read(&mut [0]).unwrap(), 0);
}

#[test]
fn makes_a_directory() {
    fs::create_dir(at("directory")).unwrap_err();
}

#[test]
fn makes_a_file() {
    File::create_new(at("file")).unwrap_err();
}

#[cfg(unix)]
#[test]
fn makes_a_link() {
    std::os::unix::fs::symlink("source", at("link")).unwrap_err();
}

#[test]
fn opens_a_directory() {
    File::options().write(true).open(at("opened")).unwrap_err();
}

#[test]
fn removes_a_full_directory() {
    fs::remove_dir(at("full")).unwrap_err();
}

#[test]
fn renames_over_a_full_directory() {
    fs::rename(at("from"), at("to")).unwrap_err();
}

#[test]
fn writes_a_protected_file() {
    fs::write(at("protected"), "").unwrap_err();
}

#[test]
fn writes_below_a_file() {
    fs::write(at("plain/x"), "").unwrap_err();
}

#[test]
fn writes_below_nothing() {
    fs::write(at("nothing/x"), "").unwrap_err();
}
"#;

/// Contract (the reuse of a test case): what a call that can write found at its path is an input. A write that fails
/// tells the case what is there, and an open that can read a file and change it gives the case its bytes. Catches a
/// tracer that drops each write that failed: a case that wants the failure kept its pass after its cause was gone. It
/// also catches a lock file that keeps its case from reuse, and a reused case that does not change its file. Oracle:
/// each case asserts the state before the change, so it must fail after it, and `count` counts the runs. On Linux, the
/// same cases run as static programs too, whose calls `sr` supervises. It records a write before the call, so each
/// failed write is an effect there, and only the case of the lock keeps its pass. On Windows, a removal or a rename first
/// opens its path with the right to delete it, which is an effect too.
#[test]
fn a_case_runs_again_after_a_change_of_what_its_write_found() {
    for (supervised, scratch) in traced_cases("test-reuse-writes", WRITE_CASES) {
        for file in [
            "directory/x",
            "file",
            "from/x",
            "full/x",
            "link",
            "lock",
            "name",
            "opened/x",
            "plain",
            "source",
            "to/x",
        ] {
            scratch.write(&format!("util/{file}"), "");
        }
        scratch.write("util/count", "0");
        scratch.write("util/protected", "");
        let util = scratch.0.join("util");
        let protected = util.join("protected");
        let free = fs::metadata(&protected).unwrap().permissions();
        let mut rights = free.clone();
        rights.set_readonly(true);
        age(&scratch.0);
        fs::set_permissions(&protected, rights).unwrap();
        let mut cases = vec![
            "counts",
            "links_to_a_new_name",
            "locks_an_empty_file",
            "makes_a_directory",
            "makes_a_file",
            "opens_a_directory",
            "removes_a_full_directory",
            "renames_over_a_full_directory",
            "writes_a_protected_file",
            "writes_below_a_file",
            "writes_below_nothing",
        ];
        if cfg!(unix) {
            cases.insert(5, "makes_a_link");
        }
        let effect = |name: &str| name == "counts" || cfg!(windows) && name.ends_with("_a_full_directory");
        let kept = |name| name == "locks_an_empty_file" || !supervised && !effect(name);
        let run = |reused| Vec::from_iter(cases.iter().map(|&name| (name.to_owned(), reused && kept(name))));
        assert_eq!(reuses(&scratch, &[]), [run(false), run(true)], "{supervised}");
        for dir in ["directory", "opened", "to"] {
            fs::remove_dir_all(util.join(dir)).unwrap();
        }
        for file in ["file", "full/x", "link", "name", "plain"] {
            fs::remove_file(util.join(file)).unwrap();
        }
        for dir in ["nothing", "plain"] {
            fs::create_dir(util.join(dir)).unwrap();
        }
        fs::set_permissions(&protected, free).unwrap();
        scratch.write("util/opened", "");
        scratch.write("util/lock", "two");
        assert_eq!(failed(&scratch, &[]), cases[1..], "{supervised}");
        assert_eq!(fs::read_to_string(util.join("count")).unwrap(), "3", "{supervised}");
    }
}

/// Contract: on Apple silicon, a program that cannot load the tracer runs as it does without subrosa: from a build script,
/// as the interpreter of a script, and as the first process of a test. It leaves no record, so its test runs each time.
/// Such a program has only an Intel part, or an `arm64e` part, which the kernel takes before an `arm64` part. Catches the
/// library of the tracer in its environment: dyld cannot load that library there, and ends the program with SIGABRT.
/// Oracle: each program runs its arguments, by hand.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn a_program_that_cannot_load_the_tracer_runs_in_a_build_script_and_in_a_test() {
    let scratch = Scratch::new("foreign");
    scratch.write(
        "run.c",
        "#include <unistd.h>\nint main(int count, char **args) { return execv(args[1], args + 1); }\n",
    );
    let mut starts = Vec::new();
    let programs: [(&str, &[&str]); 3] = [
        ("intel", &["-arch", "x86_64"]),
        ("signed", &["-arch", "arm64e"]),
        ("both", &["-arch", "arm64", "-arch", "arm64e"]),
    ];
    for (name, parts) in programs {
        let [source, program, script] = ["run.c", name, &format!("{name}.sh")].map(|name| scratch.0.join(name));
        let mut cc = std::process::Command::new("cc");
        cc.args(parts).arg("-o").args([&program, &source]);
        assert!(cc.status().unwrap().success());
        fs::write(&script, format!("#!{} /usr/bin/true\n", program.display())).unwrap();
        fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        starts.extend([program, script]);
    }
    let runner = format!("\n[target.\"cfg(all())\"]\nrunner = [{:?}]\n", starts[0]);
    scratch.root(&["util", "app"], &runner);
    scratch.write(
        "util/build.rs",
        &format!(
            "fn main() {{\n    for program in {starts:?} {{\n        \
             let status = std::process::Command::new(program).arg(\"/usr/bin/true\").status().unwrap();\n        \
             assert!(status.success(), \"{{program}}: {{status}}\");\n    }}\n}}\n"
        ),
    );
    scratch.write("util/src/lib.rs", "#[test]\nfn passes() {}\n");
    let fresh = vec![("passes".to_owned(), false)];
    assert_eq!(reuses(&scratch, &[]), [fresh.clone(), fresh]);
}

/// A failing selection still reports the reused pass. A fresh verification must never count as reuse.
#[test]
fn a_mixed_failure_reports_the_reused_pass() {
    let scratch = reuse_cases(
        "mixed-summary",
        r#"
#[test] fn chosen_pass() {}
#[test] fn chosen_fresh() { let _ = std::time::SystemTime::now(); }
#[test] fn chosen_failure() { panic!("expected"); }
#[test] fn other() {}
"#,
    );
    let run = |args: &[&str]| {
        let output = scratch.sr(&[&["test", "test:chosen_*"][..], args].concat());
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert!(run(&[]).contains("1 test failed · 2 passed"));
    let summary = run(&[]);
    assert!(
        summary.contains("1 test failed · 2 passed (1 reused from this machine)"),
        "{summary}"
    );
    let checked = run(&["--verify-reuse"]);
    assert!(checked.contains("1 ran for verification · 1 matched"), "{checked}");
    assert!(!checked.contains("reused from this machine"), "{checked}");
}

/// A test sees an empty wrapper and its own jobserver. The caller's copies cannot invalidate a pass.
/// It sees that jobserver in `MAKEFLAGS` alone, which a nested `make` replaces for its children. Catches a
/// `CARGO_MAKEFLAGS` that these children read first, so that they wait for a token that never comes. Oracle: the order in
/// which the `jobserver` crate reads the variables, and `cargo test`, which gives a test neither.
#[test]
fn only_effective_test_inputs_invalidate_an_enumeration() {
    let scratch = reuse_cases(
        "effective-env",
        r#"
#[test] fn effective() {
    let vars: Vec<_> = std::env::vars_os().collect();
    assert!(vars.iter().any(|(name, value)| name == "RUSTC_WRAPPER" && value.is_empty()));
    let flags = |wanted: &str| vars.iter().find(|(name, _)| name == wanted).map(|(_, value)| value.to_string_lossy());
    assert!(!flags("MAKEFLAGS").unwrap().starts_with("caller"));
    assert_eq!(flags("CARGO_MAKEFLAGS"), None);
}
"#,
    );
    for (value, expected) in [("caller1", false), ("caller2", true)] {
        let output = scratch
            .command(&["--format", "json", "test"])
            .env("RUSTC_WRAPPER", value)
            .env("MAKEFLAGS", value)
            .env("CARGO_MAKEFLAGS", value)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{text}");
        let case = Json::parse(records(&text, "case")[0]);
        assert_eq!(*case.get("reused") != Json::Null, expected, "{text}");
    }
}

/// A private temporary directory replaces only the host's own names. The other names remain test inputs.
#[test]
fn an_inherited_temporary_variable_can_turn_a_pass_into_a_failure() {
    let scratch = reuse_cases(
        "inherited-temp",
        r#"
#[test] fn reads_inherited() {
    let key = if cfg!(windows) { "TMPDIR" } else { "TMP" };
    assert_eq!(std::env::var(key).unwrap(), "before");
}
"#,
    );
    let key = if cfg!(windows) { "TMPDIR" } else { "TMP" };
    for (value, code) in [("before", 0), ("after", 1)] {
        let output = scratch
            .command(&["--format", "json", "test"])
            .env(key, value)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(code), "{text}");
        let case = Json::parse(records(&text, "case")[0]);
        assert_eq!(
            case.get("outcome").text(),
            if code == 0 { "passed" } else { "failed" },
            "{text}"
        );
    }
}

/// Two traces without a result can skip the next trace across callers and causes. The process must still run.
/// A seed, verification or a new argument must restore tracing for both private and shared processes.
#[test]
fn two_unsaved_passes_skip_only_the_trace_of_the_same_launch() {
    for shared in [false, true] {
        let scratch = reuse_cases(
            "unsaved-passes",
            r#"
#[test]
fn changing() {
    match std::env::var("CALLER").unwrap().as_str() {
        "write" => std::fs::write("outside", "one").unwrap(),
        "socket" => drop(std::net::UdpSocket::bind("127.0.0.1:0").unwrap()),
        "clean" => (),
        _ => panic!("the fresh process saw the new value"),
    }
}
"#,
        );
        if shared {
            scratch.root(
                &["util"],
                "[test.groups.cases]\ntests = [\"crate:cases\"]\nprocess = \"shared\"\n",
            );
        }
        age(&scratch.0);
        let run = |caller: &str, args: &[&str], result: &str| {
            let output = scratch
                .command(&[&["--format", "json", "test"][..], args].concat())
                .env("CALLER", caller)
                .output()
                .unwrap();
            let text = String::from_utf8(output.stdout).unwrap();
            assert_eq!(output.status.code(), Some(i32::from(caller == "fail")), "{text}");
            let case = Json::parse(records(&text, "case")[0]);
            let decision = case.get("reuse");
            assert_eq!(*case.get("reused"), Json::Null, "{text}");
            assert_eq!(decision.get("result").text(), result, "{text}");
            // A run with no trace keeps the cause of the last one. A failure and a saved pass have none.
            let program = &deps(&scratch.0)[0];
            let cause = match result {
                "external-write" => format!("`{program}` wrote `util/outside`"),
                "external-socket" | "untraced" => format!("`{program}` opened a socket"),
                _ => String::new(),
            };
            assert_eq!(decision.get("cause").text(), cause, "{text}");
            if matches!(result, "untraced" | "failed") {
                assert_eq!(decision.get("execution").text(), "untraced", "{text}");
                assert_eq!(decision.get("recorded").text(), "external-socket", "{text}");
            }
        };
        run("write", &[], "external-write");
        run("socket", &[], "external-socket");
        run("clean", &[], "untraced");
        let why = explain(&scratch, "changing");
        assert_eq!(why.get("previous").text(), "external-socket");
        assert_eq!(why.get("execution").text(), "untraced");
        run("socket", &["--seed", "42"], "external-socket");
        run("socket", &["--verify-reuse"], "external-socket");
        run("fail", &[], "failed");
        run("write", &[], "external-write");
        run("socket", &[], "external-socket");
        run("clean", &["--", "--show-output"], "eligible");
    }
}

/// A saved clock exclusion skips tracing. It must still give a shared process its private directory and empty wrapper.
#[test]
fn an_untraced_shared_test_keeps_its_private_environment() {
    let scratch = reuse_cases(
        "shared-environment",
        r#"
#[test] fn clock() {
    let _ = std::time::SystemTime::now();
    assert_eq!(std::env::var("RUSTC_WRAPPER").as_deref(), Ok(""));
    assert!(std::env::temp_dir().is_dir());
}
"#,
    );
    let mut manifest = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    manifest.push_str("\n[test.groups.cases]\ntests = [\"crate:cases\"]\nprocess = \"shared\"\n");
    scratch.write("subrosa.toml", &manifest);
    for execution in ["missing-history", "untraced"] {
        let output = scratch
            .command(&["--format", "json", "test"])
            .env("RUSTC_WRAPPER", "caller")
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{text}");
        let case = Json::parse(records(&text, "case")[0]);
        assert_eq!(case.get("reuse").get("execution").text(), execution, "{text}");
    }
}

/// Only the grandchild reads the variable. A stale pass would hide its failure after the value changes.
#[test]
fn a_grandchild_observes_a_changed_variable() {
    let scratch = reuse_cases(
        "variable-tree",
        r#"
#[test] fn reads() {
    use std::{env, process::Command};
    let next = match env::var("DEPTH").as_deref() {
        Err(env::VarError::NotPresent) => "child",
        Ok("child") => "grandchild",
        Ok("grandchild") => {
            assert_eq!(env::var("CALLER").unwrap(), "first");
            return;
        }
        other => panic!("{other:?}"),
    };
    let status = Command::new(env::current_exe().unwrap()).args(["--exact", "reads"])
        .env("DEPTH", next).status().unwrap();
    assert!(status.success());
}
"#,
    );
    for (value, outcome, reused) in [
        ("first", "passed", false),
        ("first", "passed", true),
        ("second", "failed", false),
    ] {
        let output = scratch
            .command(&["--format", "json", "test"])
            .env("CALLER", value)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let case = Json::parse(records(&text, "case")[0]);
        assert_eq!(
            (case.get("outcome").text(), *case.get("reused") != Json::Null),
            (outcome, reused),
            "{text}"
        );
    }
}

/// A case can read an inherited variable by enumerating the environment.
/// A cached pass must fail when the variable changes and the assertion becomes false.
/// When a fixture also changes, the recorded decision must identify the environment before it samples the file.
#[test]
fn a_case_that_enumerates_its_environment_sees_a_changed_value() {
    let cases = r#"#[test]
fn reads_environment() {
    let _ = std::fs::read("fixture").unwrap();
    let value = std::env::vars_os().find(|(name, _)| name == "CALLER").unwrap().1;
    assert_eq!(value, "before");
}
"#;
    let scratch = reuse_cases("test-enumerated-variable", cases);
    scratch.write("util/fixture", "first");
    let manifest = scratch.0.join("subrosa.toml");
    let mut text = fs::read_to_string(&manifest).unwrap();
    text.push_str("\n[profile.test]\ndebug = \"none\"\n");
    scratch.write("subrosa.toml", &text);
    age(&scratch.0);
    let run = |value, code, outcome| {
        let ran = scratch
            .command(&["--format", "json", "test", "-p", "util", "test:reads_environment"])
            .env("CALLER", value)
            .env("TERMINAL", value)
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
    assert_eq!(explain(&scratch, "reads_environment").get("execution").text(), "reused");
    scratch.write("util/fixture", "second");
    run("after", 1, "failed");
    let why = explain(&scratch, "reads_environment");
    assert_eq!(why.get("previous").text(), "environment-changed");
    assert_eq!(why.get("result").text(), "failed");
    let names = ["CALLER", "TERMINAL"];
    assert_eq!(why.get("environment").get("changed").texts(), names);
    let human = scratch.sr(&["why", "reuse", "reads_environment"]);
    let text = String::from_utf8(human.stdout).unwrap();
    assert!(text.contains(&names.join(", ")), "{text}");
    assert!(!text.contains("before") && !text.contains("after"), "{text}");
}

/// Contract (`docs/agents/test.md`): no test inherits a variable that names the login or the shell of its caller, so a new
/// SSH session or a `cd` keeps each pass with no setting. The manifest and the CLI remove more values before the launch.
/// Catches such a variable that a case reads by its name or through enumeration, which loses each pass on Linux. A
/// changed native value must invalidate both passes. The last report explains the change even after the notes go.
#[test]
fn a_new_login_or_shell_keeps_each_pass_and_other_changes_name_their_variables() {
    let unset = [
        "SSH_CLIENT",
        "SSH_CONNECTION",
        "SSH_TTY",
        "XDG_SESSION_ID",
        "OLDPWD",
        "SHLVL",
        "_",
        "MANIFEST",
        "COMMAND",
    ];
    let scratch = reuse_cases(
        "test-sessions",
        &format!(
            r#"
#[test] fn one() {{
    for unset in {unset:?} {{
        assert_eq!(std::env::var_os(unset), None);
        assert!(!std::env::vars_os().any(|(key, _)| key == unset));
    }}
}}
#[test] fn two() {{ one(); }}
"#
        ),
    );
    let manifest = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write(
        "subrosa.toml",
        &format!("{manifest}\n[test]\nunset-env = [\"MANIFEST\"]\n"),
    );
    age(&scratch.0);
    let run = |session: &str, phase: u8, extra: &[&str]| {
        let args = ["--format", "json", "test", "--unset-env", "COMMAND"];
        let mut command = scratch.command(&[&args[..], extra].concat());
        for key in unset {
            let key = if cfg!(windows) {
                key.to_lowercase()
            } else {
                key.to_owned()
            };
            command.env(key, session);
        }
        #[cfg(unix)]
        let value = {
            use std::os::unix::ffi::OsStringExt as _;
            std::ffi::OsString::from_vec(vec![0xff, phase])
        };
        #[cfg(windows)]
        let value = format!("native-{phase}");
        command
            .env("RAW", value)
            .env(if phase == 1 { "OLD" } else { "NEW" }, "");
        let output = command.env("PRIVATE", "secret-87f32").output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{text}");
        assert!(!text.contains("secret-87f32"), "{text}");
        Json::parse(records(&text, "tests")[0])
    };
    assert_eq!(*run("first", 1, &[]).get("executed"), Json::Number(2));
    assert_eq!(*run("second", 1, &[]).get("reused"), Json::Number(2));
    let notes = || {
        fs::read_dir(scratch.0.join("store/test-env-v1"))
            .unwrap()
            .map(|e| e.unwrap().path())
    };
    let files: Vec<_> = notes().collect();
    let [only] = files.as_slice() else { panic!("{files:?}") };
    assert!(!String::from_utf8_lossy(&fs::read(only).unwrap()).contains("secret-87f32"));
    let misses = run("third", 2, &[]);
    let expected = Json::parse(r#"[{"id":1,"cases":2,"added":["NEW"],"removed":["OLD"],"changed":["RAW"]}]"#);
    assert_eq!(misses.get("environment_changes"), &expected, "{misses:?}");
    for file in notes() {
        fs::write(file, b"corrupt").unwrap();
    }
    let report = scratch.sr(&["--format", "json", "why", "reuse"]);
    let text = String::from_utf8(report.stdout).unwrap();
    let summary = Json::parse(records(&text, "reuse-summary")[0]);
    assert_eq!(summary.get("environment_changes"), &expected);
    assert_eq!(explain(&scratch, "one").get("environment"), &expected.items()[0]);
    let human = String::from_utf8(scratch.sr(&["why", "reuse"]).stdout).unwrap();
    assert_eq!(human.matches("RAW").count(), 1, "{human}");
    assert!(human.contains("Environment #1 · 2 tests"), "{human}");
    let unknown = run("fourth", 3, &[]);
    assert_eq!(
        *unknown.get("executed_by_reason").get("environment-changed"),
        Json::Number(2)
    );
    assert_eq!(*unknown.get("environment_changes"), Json::Null);
    let verified = run("fifth", 3, &["--verify-reuse"]);
    assert_eq!(*verified.get("matched"), Json::Number(2));
    assert_eq!(*verified.get("reused"), Json::Number(0));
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

/// A JSON client can act on a final pass while a later case of its binary and another binary run. A later failure must
/// still fail the command. A record that waits for the end of its binary or for the summary leaves both at the barrier.
/// The failure then goes first and holds the one place of `-j 1`. A saved pass needs no place, so its record still comes.
#[test]
fn own_machine_a_final_case_precedes_an_independent_failure() {
    use std::{
        io::{BufRead as _, BufReader},
        process::Stdio,
        sync::mpsc,
        time::Duration,
    };
    let waits = r#"#[test] fn waits() { std::fs::File::open("gate").unwrap().lock_shared().unwrap(); }"#;
    let scratch = reuse_cases("case-stream", &format!("#[test] fn ready() {{}}\n{waits}\n"));
    let manifest = fs::read_to_string(scratch.0.join("util/subrosa.toml")).unwrap();
    scratch.write(
        "util/subrosa.toml",
        &format!("{manifest}\n[crates.later]\nkind = \"test\"\npath = \"later.rs\"\n"),
    );
    scratch.write(
        "util/later.rs",
        r#"
#[test] fn later() {
    let gate = std::fs::File::open("later-gate").unwrap();
    std::fs::write("waiting", "").unwrap();
    gate.lock_shared().unwrap();
    panic!("released");
}
"#,
    );
    scratch.root(&["util"], "\n[test]\ntimeout = 90\n");
    let [gate, later] = ["util/gate", "util/later-gate"].map(|name| fs::File::create(scratch.0.join(name)).unwrap());
    let waiting = scratch.0.join("util/waiting");
    // Windows refuses a read of a locked file. The saved pass of `waits` read `gate`, so the second run leaves it free.
    for (jobs, saved, held) in [("2", 0, &[&gate, &later][..]), ("1", 2, &[&later])] {
        held.iter().for_each(|file| file.lock().unwrap());
        let mut child = scratch
            .command(&["--format", "json", "test", "-j", jobs])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (pass, first) = mpsc::sync_channel(1);
        let reader = std::thread::spawn(move || {
            let mut lines = String::new();
            for line in output.lines() {
                let line = line.unwrap();
                if line.starts_with(r#"{"type":"case","#) && Json::parse(&line).get("name").text() == "ready" {
                    pass.try_send(()).unwrap();
                }
                lines.push_str(&line);
                lines.push('\n');
            }
            lines
        });
        let mut guard = super::reaped::Reaped(Some(child));
        super::await_file(&waiting, guard.0.as_mut().unwrap(), &waiting);
        let ready = first.recv_timeout(Duration::from_secs(15));
        held.iter().for_each(|file| file.unlock().unwrap());
        let status = super::exit_of(guard.0.take().unwrap(), "test feedback");
        let text = reader.join().unwrap();
        fs::remove_file(&waiting).unwrap();
        assert_eq!(ready, Ok(()), "{text}");
        assert_eq!(status.code(), Some(1), "{text}");
        assert_eq!(
            super::case_outcomes(&text),
            ["cases ready passed", "cases waits passed", "later later failed"]
        );
        let [summary] = records(&text, "tests")[..] else {
            panic!("{text}")
        };
        let summary = Json::parse(summary);
        assert_eq!(summary.get("passed"), &Json::Number(2));
        assert_eq!(summary.get("failed"), &Json::Number(1));
        assert_eq!(text.matches(r#""origin":"this machine""#).count(), saved, "{text}");
        assert!(text.contains("SR5077"), "{text}");
    }
}

/// Contract: the trace records of a command never stay in the memory of the host. A command that a person kills leaves
/// them, and the next command removes them. Catches records that take memory until the next boot. Oracle: the memory map
/// of the case names its record (`proc_pid_maps(5)`), which is below `/dev/shm` on a host with room there.
#[cfg(target_os = "linux")]
#[test]
fn own_machine_the_next_command_removes_the_records_of_a_killed_one() {
    let case = r#"
#[test] fn waits() {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    let record = maps.split_whitespace().find(|word| word.contains(".records/")).unwrap();
    std::fs::write("name", record).unwrap();
    std::fs::rename("name", "records").unwrap();
    std::fs::File::open("gate").unwrap().lock_shared().unwrap();
}
"#;
    let scratch = reuse_cases("records-killed", case);
    let gate = fs::File::create(scratch.0.join("util/gate")).unwrap();
    gate.lock().unwrap();
    let name = scratch.0.join("util/records");
    let records = || {
        let record = fs::read_to_string(&name).unwrap();
        fs::remove_file(&name).unwrap();
        std::path::Path::new(&record).ancestors().nth(2).unwrap().to_owned()
    };
    let child = scratch.command(&["test"]).stdout(std::process::Stdio::null()).spawn();
    let mut child = super::reaped::Reaped(Some(child.unwrap()));
    super::await_file(&name, child.0.as_mut().unwrap(), &name);
    // After the kill, the command of another test can be the next one.
    let left = records();
    assert!(left.is_dir(), "{}", left.display());
    let mut killed = child.0.take().unwrap();
    killed.kill().unwrap();
    killed.wait().unwrap();
    gate.unlock().unwrap();
    let output = scratch.sr(&["test"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let own = records();
    let stays = [left, own].map(|dir| dir.starts_with("/dev/shm") && dir.exists());
    assert_eq!(stays, [false, false]);
}

/// Contract: a program finds three entries more in its memory map than with no tracer: the code of the tracer, its data,
/// and its record. Catches a library that only the tracer needs, and each segment more. A test of `sharded-slab` reads
/// its map before and after a change of its heap. With ten entries more, the text of the map took a larger buffer from
/// that heap, so the test passed under Cargo alone. Oracle: the map of the same program with no `sr` (`proc_pid_maps(5)`).
/// The space that the loader keeps between two segments has no access.
#[cfg(target_os = "linux")]
#[test]
fn the_tracer_adds_three_entries_to_the_memory_map_of_a_program() {
    let case = r#"
#[test] fn maps() {
    std::fs::write("maps", std::fs::read("/proc/self/maps").unwrap()).unwrap();
    std::fs::write("program", std::env::current_exe().unwrap().to_str().unwrap()).unwrap();
}
"#;
    let scratch = reuse_cases("tracer-maps", case);
    let dir = scratch.0.join("util");
    // The files that the program maps: those of the tracer, and each other one.
    let files = || {
        let maps = fs::read_to_string(dir.join("maps")).unwrap();
        let entries = maps.lines().filter(|line| line.contains('/') && !line.contains("---p"));
        let mut names = Vec::from_iter(entries.map(|line| match line.contains(".records/") {
            true => "the record",
            false => line.rsplit('/').next().unwrap(),
        }));
        names.sort_unstable();
        (names.into_iter().map(str::to_owned))
            .partition::<Vec<_>, _>(|name| ["libsr_tracer.so", "the record"].contains(&name.as_str()))
    };
    let output = scratch.sr(&["test"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (tracer, others) = files();
    let program = fs::read_to_string(dir.join("program")).unwrap();
    let plain = Command::new(program).current_dir(&dir).output().unwrap();
    assert!(plain.status.success(), "{plain:?}");
    // An `sr` that runs this test traces the plain run too, so only the other files compare.
    assert_eq!(others, files().1);
    assert_eq!(tracer, ["libsr_tracer.so", "libsr_tracer.so", "the record"]);
}

/// The workspace of a test of the cost of reuse: the crate `cases` of the package `util` holds `cases`.
fn reuse_cases(name: &str, cases: &str) -> Scratch {
    let scratch = Scratch::new(name);
    let root = format!(
        "[workspace]\nmembers = [\"util\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write("util/subrosa.toml", CASES);
    scratch.write("util/cases.rs", cases);
    scratch
}

/// The manifest of a package whose one test crate is `cases.rs`.
const CASES: &str = "[package]\nname = \"util\"\n\n[crates.util]\nkind = \"lib\"\ntest = false\ndoctest = false\n\n\
                     [crates.cases]\nkind = \"test\"\npath = \"cases.rs\"\n";

/// The workspace of [`reuse_cases`] for each way of the trace: with the tracer in each program, and on Linux also with
/// static programs, whose calls `sr` supervises (`true`).
fn traced_cases(name: &str, cases: &str) -> impl Iterator<Item = (bool, Scratch)> {
    [false, true]
        .into_iter()
        .take(if cfg!(target_os = "linux") { 2 } else { 1 })
        .map(move |supervised| {
            let scratch = reuse_cases(name, cases);
            if supervised {
                let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
                let flags = "\n[target.\"cfg(all())\"]\nrustflags = [\"-C\", \"target-feature=+crt-static\"]\n";
                scratch.write("subrosa.toml", &(root + flags));
            }
            (supervised, scratch)
        })
}

/// The child signals after its tracer starts. A detached child stays alive until the runner removes its private directory.
const CHILD: &str = r#"
#[test]
fn parent() {
    use std::{env, io::BufRead, process::{Command, Stdio}, time::{Duration, Instant}};
    if env::var_os("CHILD").is_some() {
        println!("\nready");
        let limit = Instant::now() + Duration::from_secs(30);
        while env::temp_dir().is_dir() && Instant::now() < limit {
            std::thread::park_timeout(Duration::from_millis(20));
        }
        return;
    }
    let mut command = Command::new(env::current_exe().unwrap());
    let detach = env::var_os("DETACH").is_some();
    #[cfg(unix)]
    if detach {
        use std::os::unix::process::CommandExt;
        std::fs::write("outside", "saved").unwrap();
        command.process_group(0);
    }
    let mut child = command.args(["--exact", "parent", "--nocapture"]).env("CHILD", "yes")
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let output = std::io::BufReader::new(child.stdout.take().unwrap());
    assert!(output.lines().take(8).any(|line| line.unwrap() == "ready"));
    if !detach {
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
    }
}
"#;

/// A waited child cannot add another event. Rejecting its missing end would trace the same pass forever.
#[test]
fn a_case_that_kills_and_waits_for_its_child_reuses_the_pass() {
    let scratch = reuse_cases("waited-child", CHILD);
    age(&scratch.0);
    let expected = |warm| vec![("parent".to_owned(), warm)];
    assert_eq!(reuses(&scratch, &[]), [expected(false), expected(true)]);
}

/// A live child in another group leaves the trace incomplete. The pass cannot serve another run.
/// Catch a missing program or external write in `sr why reuse`. Each prevents reuse independently.
#[cfg(unix)]
#[test]
fn a_live_child_outside_the_group_keeps_the_trace_incomplete() {
    let scratch = reuse_cases("live-child", CHILD);
    let output = scratch.command(&["test"]).env("DETACH", "yes").output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let why = explain(&scratch, "parent");
    assert_eq!(why.get("result").text(), "incomplete-trace");
    let program = &deps(&scratch.0)[0];
    let cause = format!("`{program}` ended before its record. `{program}` wrote `util/outside`");
    assert_eq!(why.get("cause").text(), cause);
    let human = scratch.sr(&["why", "reuse", "test:parent"]);
    let text = String::from_utf8(human.stdout).unwrap();
    assert!(
        text.ends_with(&format!("Incomplete trace\n  Cause      {cause}\n")),
        "{text}"
    );
}

/// The cases of [`two_worktrees_run_each_test_once`]. Each `free` case passes in each checkout. Each other one finds
/// where its checkout is, or reads a file outside it, and fails in `second`.
const PLACES: &str = r#"use std::{env, fs, path::Path, process::Command};

/// The text of a file. The read also asks for each field of the file, and each checkout gives it another time.
fn line(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap().trim().to_owned()
}

fn first(path: impl AsRef<Path>) {
    let path = path.as_ref().display().to_string();
    assert!(!path.contains("second"), "{path}");
}

#[test]
fn free_adds() {
    assert_eq!(1 + 1, 2);
}

#[test]
fn free_examines() {
    assert!(Path::new("src").is_dir());
}

#[test]
fn free_reads() {
    assert_eq!([line("input.txt"), line("../../shared.txt")], ["ok", "ok"]);
}

#[test]
fn free_starts() {
    let program = env::args_os().next().unwrap();
    assert!(Command::new(program).arg("--list").output().unwrap().status.success());
}

#[test]
fn free_writes() {
    fs::write(env::temp_dir().join("free"), "ok").unwrap();
}

#[test]
fn directory() {
    first(env::current_dir().unwrap());
}

#[test]
fn program() {
    first(env::current_exe().unwrap());
}

#[test]
fn variable() {
    first(env::var_os("CARGO_MANIFEST_DIR").unwrap());
}

#[test]
fn real_path() {
    first(fs::canonicalize("input.txt").unwrap());
}

#[test]
fn absolute_name() {
    assert_eq!(line(line("path.txt")), "ok");
}

#[test]
fn outside_file() {
    assert_eq!(line("../../../outside.txt"), "ok");
}

#[test]
fn name_from_above() {
    env::set_current_dir("../../..").unwrap();
    assert_eq!(line("first/named.txt"), "ok");
}

#[cfg(target_os = "linux")]
#[test]
fn shell() {
    let output = Command::new("sh").args(["-c", "pwd"]).output().unwrap();
    first(String::from_utf8(output.stdout).unwrap());
}
"#;

/// The checkouts `first` and `other/second` of one commit below `scratch`, each with a workspace of `files` in `ws`. Both
/// have the store of `scratch`.
fn checkouts(scratch: &Scratch, files: &[(&str, &str)]) -> [PathBuf; 2] {
    let roots = ["first", "other/second"].map(|name| {
        fs::create_dir_all(scratch.0.join(name).join(".git")).unwrap();
        for (path, text) in files {
            scratch.write(&format!("{name}/ws/{path}"), text);
        }
        scratch.0.join(name).join("ws")
    });
    age(&scratch.0);
    roots
}

/// The exit code of `sr test <args>` in the workspace at `root`, then each selected case by its name with its outcome, or
/// with `reused` or `matched`.
fn tested(scratch: &Scratch, root: &Path, args: &[&str]) -> (Option<i32>, Vec<(String, String)>) {
    let mut command = scratch.command(&[&["--format", "json", "test"], args].concat());
    let output = command.current_dir(root).output().unwrap();
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut cases: Vec<_> = (records(&stdout, "case").into_iter().map(Json::parse))
        .filter(|case| case.get("outcome").text() != "filtered")
        .map(|case| {
            let reused = *case.get("reused") != Json::Null;
            let end = match case.get("reuse").get("verification").text() {
                "matched" => "matched",
                _ if reused => "reused",
                _ => case.get("outcome").text(),
            };
            (case.get("name").text().to_owned(), end.to_owned())
        })
        .collect();
    cases.sort();
    (output.status.code(), cases)
}

/// Contract: two worktrees of one commit run each test one time. A test that finds where its checkout is runs again in
/// the other worktree: it asks for its directory, its program, a variable or a real path, it names a file by an absolute
/// name or from a directory above its checkout, or it starts a shell. So does a test that reads another file outside its
/// checkout. A failure stays in the worktree of its run. Catches a key with the path of the checkout, with the time of a
/// file that the test reads there, or with the identity of a directory, with which each new worktree ran each test again.
/// Catches a pass that hides what the test finds in the other place. Oracle: the text of each case, by hand. A program of
/// Windows gets its absolute path as its first argument, and no hook sees the calls of a static program of Linux. There
/// each test runs once in each worktree. The absolute name is the real one, because an 8.3 short name of Windows names no
/// file of the checkout.
#[test]
fn two_worktrees_run_each_test_once() {
    let bound = [
        "absolute_name",
        "directory",
        "name_from_above",
        "outside_file",
        "program",
        "real_path",
        #[cfg(target_os = "linux")]
        "shell",
        "variable",
    ];
    for supervised in [false, cfg!(target_os = "linux")] {
        let scratch = Scratch::new("two-worktrees");
        let flags = match supervised {
            true => "\n[target.\"cfg(all())\"]\nrustflags = [\"-C\", \"target-feature=+crt-static\"]\n",
            false => "",
        };
        let named = fs::canonicalize(&scratch.0).unwrap().join("first").join("named.txt");
        scratch.write("outside.txt", "ok\n");
        scratch.write("other/outside.txt", "no\n");
        let [first, second] = checkouts(
            &scratch,
            &[
                ("subrosa.toml", &manifest(&["util"], flags)),
                ("util/subrosa.toml", CASES),
                ("util/src/lib.rs", ""),
                ("util/cases.rs", PLACES),
                ("util/input.txt", "ok\n"),
                ("util/path.txt", &format!("{}\n", named.display())),
                ("../shared.txt", "ok\n"),
                ("../named.txt", "ok\n"),
            ],
        );
        let ends = |free: &str, ends: &str| {
            let free =
                ["free_adds", "free_examines", "free_reads", "free_starts", "free_writes"].map(|name| (name, free));
            let mut cases: Vec<_> = bound.iter().map(|&name| (name, ends)).chain(free).collect();
            cases.sort_unstable();
            cases
                .into_iter()
                .map(|(name, end)| (name.to_owned(), end.to_owned()))
                .collect::<Vec<_>>()
        };
        let run = |root: &Path, args: &[&str]| tested(&scratch, root, args);
        assert_eq!(run(&first, &[]), (Some(0), ends("passed", "passed")));
        fs::write(&named, "no\n").unwrap();
        let free = if supervised || cfg!(windows) {
            "passed"
        } else {
            "reused"
        };
        assert_eq!(run(&second, &[]), (Some(1), ends(free, "failed")), "{supervised}");
        let mut failed = ends("", "failed");
        failed.retain(|(_, end)| end == "failed");
        assert_eq!(run(&second, &["--failed"]), (Some(1), failed));
        let mut verified = ends("matched", "");
        verified.retain(|(_, end)| end == "matched");
        assert_eq!(run(&second, &["--verify-reuse", "free"]), (Some(0), verified));
        fs::write(&named, "ok\n").unwrap();
        assert_eq!(run(&first, &[]), (Some(0), ends("reused", "reused")), "{supervised}");
    }
}

/// Contract: two worktrees run the doctests of a library one time, unless one of them finds where its checkout is.
/// rustdoc names each file of the library by its absolute name, and that decides no outcome. Catches a key with an
/// argument of rustdoc that holds the path of the checkout, and a pass that hides what a doctest finds in the other
/// place. Oracle: the text of each doctest, by hand.
#[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
#[test]
fn two_worktrees_run_the_doctests_of_a_library_once() {
    let scratch = Scratch::new("two-doctests");
    let library =
        |name: &str| format!("[package]\nname = \"{name}\"\n\n[crates.{name}]\nkind = \"lib\"\ntest = false\n");
    let bound = "/// ```\n/// let dir = std::env::current_dir().unwrap();\n\
                 /// assert!(!dir.display().to_string().contains(\"second\"));\n/// ```\npub fn here() {}\n";
    let [first, second] = checkouts(
        &scratch,
        &[
            ("subrosa.toml", &manifest(&["bound", "free"], "")),
            ("bound/subrosa.toml", &library("bound")),
            ("bound/src/lib.rs", bound),
            ("free/subrosa.toml", &library("free")),
            (
                "free/src/lib.rs",
                "/// ```\n/// free::one();\n/// ```\npub fn one() {}\n",
            ),
        ],
    );
    let ends = |bound: &str, free: &str| {
        [
            ("bound/src/lib.rs - here (line 1)", bound),
            ("free/src/lib.rs - one (line 1)", free),
        ]
        .map(|(name, end)| (name.to_owned(), end.to_owned()))
        .to_vec()
    };
    let run = |root: &Path| tested(&scratch, root, &[]);
    assert_eq!(run(&first), (Some(0), ends("passed", "passed")));
    assert_eq!(run(&second), (Some(1), ends("failed", "reused")));
    assert_eq!(run(&first), (Some(0), ends("reused", "reused")));
}

/// Contract: a program that comes back finds each pass that it had, as after a revert, a merge, or a switch of the
/// branch. A run of one test does not hide the passes of the other tests. Catches a history that names only the passes
/// of the last program, with which each test ran again. Oracle: the order of the edits, by hand. A run of one process
/// for some of its tests is another launch, so it runs.
#[test]
fn a_program_that_comes_back_finds_each_pass() {
    for shared in [false, true] {
        let cases = |text: &str| {
            format!("#[test]\nfn one() {{\n    assert!(!\"{text}\".is_empty());\n}}\n\n#[test]\nfn two() {{}}\n")
        };
        let scratch = reuse_cases("returned", &cases("main"));
        if shared {
            let group = "\n[test.groups.cases]\ntests = [\"crate:cases\"]\nprocess = \"shared\"\n";
            scratch.write("subrosa.toml", &manifest(&["util"], group));
        }
        age(&scratch.0);
        let run = |args: &[&str], ends: &[(&str, &str)]| {
            let ends = ends
                .iter()
                .map(|&(name, end)| (name.to_owned(), end.to_owned()))
                .collect();
            assert_eq!(tested(&scratch, &scratch.0, args), (Some(0), ends), "{shared} {args:?}");
        };
        let [passed, reused] = ["passed", "reused"].map(|end| [("one", end), ("two", end)]);
        run(&[], &passed);
        scratch.write("util/cases.rs", &cases("branch"));
        run(&[], &passed);
        scratch.write("util/cases.rs", &cases("main"));
        run(&["one"], &[("one", if shared { "passed" } else { "reused" })]);
        run(&[], &reused);
        scratch.write("util/cases.rs", &cases("branch"));
        run(&[], &reused);
    }
}

/// A cleared environment reaches the system program exactly. A system program without
/// a record cannot justify reuse, even when the assertion passes.
#[cfg(unix)]
#[test]
fn a_cleared_environment_reaches_env() {
    let scratch = reuse_cases(
        "test-env-clear",
        r#"
#[test]
fn allowlist() {
    let child = std::process::Command::new("/usr/bin/env").env_clear().env("ALLOWED", "1").output().unwrap();
    assert_eq!(child.status.code(), Some(0));
    assert_eq!(child.stdout, b"ALLOWED=1\n");
}
"#,
    );
    age(&scratch.0);
    let runs = reuses(&scratch, &[]);
    let expected = |reused| vec![("allowlist".to_owned(), reused)];
    assert_eq!(runs, [expected(false), expected(cfg!(target_os = "linux"))]);
}

/// A grandchild inherits only caller settings and reads the only variable input.
/// A missing grandchild record either defeats warm reuse or hides the changed input.
/// An empty entry in the macOS startup block hides all later settings from process readers.
#[test]
fn a_cleared_child_keeps_the_grandchild_in_the_key() {
    let scratch = reuse_cases(
        "test-env-tree",
        r#"
use std::{env, process::Command};

#[test]
fn tree() {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn sysctl(key: *const i32, n: u32, out: *mut u8, len: *mut usize, new: *const u8, size: usize) -> i32;
        }
        let key = [1, 49, std::process::id() as i32]; // CTL_KERN, KERN_PROCARGS2, pid
        let mut block = vec![0; 1024 * 1024];
        let mut len = block.len();
        // SAFETY: the key names this process. The output holds len bytes.
        assert_eq!(unsafe { sysctl(key.as_ptr(), 3, block.as_mut_ptr(), &mut len, std::ptr::null(), 0) }, 0);
        let mut strings = block[4..len].split(|&b| b == 0).skip(1).skip_while(|s| s.is_empty());
        for arg in env::args_os() {
            assert_eq!(strings.next(), Some(arg.as_encoded_bytes()));
        }
        let name = if env::var_os("SUBROSA_TRACE").is_some() { "SUBROSA_TRACE" } else { "PATH" };
        let expected = [name.as_bytes(), b"=", env::var_os(name).unwrap().as_encoded_bytes()].concat();
        assert!(strings.take_while(|s| !s.is_empty()).any(|s| s == expected), "{name}");
    }
    let loader = if cfg!(target_os = "macos") { "DYLD_INSERT_LIBRARIES" } else { "LD_PRELOAD" };
    let mut next = Command::new(env::current_exe().unwrap());
    next.args(["--exact", "tree"]);
    match env::var("SUBROSA_TRACE").as_deref() {
        Ok("caller") => {
            let library = if cfg!(target_os = "macos") { "/usr/lib/libSystem.B.dylib" } else { "libc.so.6" };
            if env::var_os("REMOVE").is_none() {
                assert_eq!(env::var(loader).unwrap(), library);
                #[cfg(unix)]
                assert_eq!(env::vars_os().count(), 2);
                assert_eq!(std::fs::read("value").unwrap(), b"one");
                return;
            }
            assert_eq!(env::var("REMOVE").unwrap(), "yes");
            assert_eq!(env::var(loader).unwrap(), "");
            next.env_remove("REMOVE").env(loader, library);
        }
        Err(env::VarError::NotPresent) => {
            assert_eq!(env::var_os("SUBROSA_TRACE_ID"), None);
            next.env_clear().env("SUBROSA_TRACE", "caller").env("REMOVE", "yes").env(loader, "");
        }
        other => panic!("{other:?}"),
    }
    let child = next.output().unwrap();
    assert_eq!(child.status.code(), Some(0), "{child:?}");
}
"#,
    );
    scratch.write("util/value", "one");
    age(&scratch.0);
    let expected = |reused| vec![("tree".to_owned(), reused)];
    assert_eq!(reuses(&scratch, &[]), [expected(false), expected(true)]);
    let verified = scratch.sr(&["--format", "json", "test", "--verify-reuse"]);
    let stdout = String::from_utf8(verified.stdout).unwrap();
    assert_eq!(verified.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains("\"verified\":1"), "{stdout}");
    scratch.write("util/value", "two");
    let changed = scratch.sr(&["--format", "json", "test"]);
    let stdout = String::from_utf8(changed.stdout).unwrap();
    assert_eq!(changed.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("\"name\":\"tree\",\"outcome\":\"failed\""), "{stdout}");
    let why = explain(&scratch, "tree");
    assert_eq!(why.get("previous").text(), "file-changed");
    assert_eq!(why.get("input").text(), "util/value");
}

/// A failed test cannot depend on another case when it runs alone.
/// The first run writes the sentinel and fails. A second launch would pass and produce a false SR5072.
/// The next command must identify the previous failure without reporting a new one.
#[test]
fn a_single_failure_never_starts_an_isolation_comparison() {
    let scratch = reuse_cases(
        "single-failure",
        r#"
#[test]
fn single() {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().append(true).create(true).open("attempts").unwrap();
    writeln!(file, "single").unwrap();
    assert_ne!(file.metadata().unwrap().len(), 7);
}
"#,
    );
    let result = scratch.sr(&["--format", "json", "test"]);
    let text = String::from_utf8(result.stdout).unwrap();
    assert_eq!(result.status.code(), Some(1), "{text}");
    assert_eq!(fs::read_to_string(scratch.0.join("util/attempts")).unwrap(), "single\n");
    assert!(!text.contains("SR5072"), "{text}");
    let counts = Json::parse(records(&text, "tests")[0]);
    assert_eq!(
        counts.get("executed_by_reason").get("missing-history"),
        &Json::Number(1)
    );
    let next = scratch.sr(&["test"]);
    let summary = String::from_utf8(next.stderr).unwrap();
    assert_eq!(next.status.code(), Some(0), "{summary}");
    assert!(summary.contains("1  Previous run failed"), "{summary}");
}

/// The decision of one case in the last recorded selection.
fn explain(scratch: &Scratch, name: &str) -> Json {
    let output = scratch.sr(&["--format", "json", "why", "reuse", name]);
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{text}");
    Json::parse(&text)
}

const CONDITIONAL: &str = r#"#[test]
fn conditional() {
    let _ = std::hash::RandomState::new();
    if std::fs::read("mode").unwrap() == b"clock" {
        let _ = std::time::SystemTime::now();
    }
}
"#;

/// A clock exclusion saves a trace only while its inputs match. An empty inventory marker once hid every later pass.
#[test]
fn a_changed_fixture_restores_reuse_and_verification_without_a_new_binary() {
    let scratch = reuse_cases("test-reuse-untraced", CONDITIONAL);
    let run = |args: &[&str]| {
        let output = scratch.sr(&[&["--format", "json", "test"][..], args].concat());
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        let case = Json::parse(records(&stdout, "case")[0]);
        let tests = Json::parse(records(&stdout, "tests")[0]);
        assert_eq!(case.get("outcome").text(), "passed", "{stdout}");
        (
            *case.get("seed") != Json::Null,
            *case.get("reused") != Json::Null,
            *tests.get("verified") == Json::Number(1),
        )
    };
    let traced = (true, false, false);
    let reused = (true, true, false);
    let verified = (true, false, true);
    scratch.write("util/mode", "clock");
    assert_eq!(run(&[]), traced);
    assert_eq!(run(&[]), (false, false, false));
    let excluded = explain(&scratch, "conditional");
    assert_eq!(excluded.get("previous").text(), "realtime-clock");
    assert_eq!(excluded.get("execution").text(), "untraced");
    assert_eq!(run(&["--verify-reuse"]), traced);
    let summary = scratch.sr(&["--format", "json", "why", "reuse"]);
    let text = String::from_utf8(summary.stdout).unwrap();
    let counts = Json::parse(records(&text, "reuse-summary")[0]);
    assert_eq!(counts.get("candidates"), &Json::Number(0));
    assert_eq!(counts.get("excluded"), &Json::Number(1));
    assert_eq!(counts.get("executed_by_reason").get("realtime-clock"), &Json::Number(1));
    scratch.write("util/mode", "clean");
    assert_eq!(run(&[]), traced);
    assert_eq!(run(&[]), reused);
    assert_eq!(run(&["--verify-reuse"]), verified);
    scratch.write("util/mode", "clock");
    assert_eq!(run(&[]), traced);
    scratch.write("util/mode", "clean");
    assert_eq!(run(&["--seed", "42"]), traced);
    assert_eq!(run(&["--seed", "42"]), reused);
    assert_eq!(run(&["--seed", "43"]), traced);
    assert_eq!(explain(&scratch, "conditional").get("previous").text(), "seed");
    assert_eq!(run(&["--verify-reuse"]), verified);
    assert_eq!(run(&[]), reused);
    // History stores the 32-byte result key 44 bytes before the case name.
    let path = scratch.0.join("store");
    let files = fs::read_dir(path.join("history-v7")).unwrap();
    let (history, note) = files
        .map(|entry| entry.unwrap().path())
        .map(|path| (path.clone(), fs::read(path).unwrap()))
        .find(|(_, bytes)| bytes[..bytes.len() - 32].ends_with(b"conditional"))
        .unwrap();
    let at = note.len() - 32 - "conditional".len() - 44;
    let key = subrosa::digest::B3::from_bytes(note[at..at + 32].try_into().unwrap());
    let result = path.join("results-v15").join(key.hex().digits(32));
    fs::remove_file(&result).unwrap();
    assert_eq!(run(&[]), traced);
    assert_eq!(
        explain(&scratch, "conditional").get("previous").text(),
        "missing-result"
    );
    fs::write(result, b"broken").unwrap();
    assert_eq!(run(&[]), traced);
    assert_eq!(
        explain(&scratch, "conditional").get("previous").text(),
        "invalid-result"
    );
    assert_eq!(run(&[]), reused);
    // Each launch has a note of its passes too, for the other worktrees.
    let launches = fs::read_dir(path.join("launches-v7")).unwrap();
    for note in launches.map(|entry| entry.unwrap().path()).chain([history]) {
        fs::write(note, b"broken").unwrap();
    }
    assert_eq!(run(&[]), traced);
    assert_eq!(
        explain(&scratch, "conditional").get("previous").text(),
        "invalid-history"
    );
    assert_eq!(run(&[]), reused);
}

/// The last selection explains the input it saw. Another edit or a filter must not erase a sibling pass.
#[test]
fn a_conditional_clock_preserves_the_other_passes_and_explains_its_recovery() {
    let scratch = reuse_cases(
        "test-reuse-mixed",
        &format!(
            "{CONDITIONAL}\n#[test] fn stable() {{}}\n\
        #[test] fn listing() {{ assert!(std::fs::read_dir(\"items\").unwrap().count() > 0); }}"
        ),
    );
    scratch.write("util/mode", "clean");
    scratch.write("util/items/a", "");
    let expected = |conditional, listing, stable| {
        vec![
            ("conditional".to_owned(), conditional),
            ("listing".to_owned(), listing),
            ("stable".to_owned(), stable),
        ]
    };
    let all = expected(true, true, true);
    let changed = || expected(false, true, true);
    assert_eq!(reuses(&scratch, &[]), [expected(false, false, false), all.clone()]);
    scratch.write("util/mode", "clock");
    assert_eq!(reuses(&scratch, &[]), [changed(), changed()]);
    scratch.write("util/mode", "clean");
    let output = scratch.sr(&["test", "test:conditional"]);
    let text = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(text.contains("File contents changed"), "{text}");
    scratch.write("util/mode", "clock");
    let why = explain(&scratch, "conditional");
    assert_eq!(why.get("recorded").text(), "realtime-clock");
    assert_eq!(why.get("previous").text(), "file-changed");
    assert_eq!(why.get("result").text(), "eligible");
    assert_eq!(why.get("input").text(), "util/mode");
    let human = scratch.sr(&["why", "reuse", "package:util", "crate:cases", "test:conditional"]);
    let text = String::from_utf8(human.stdout).unwrap();
    assert!(
        text.contains("File contents changed  util/mode") && text.contains("Eligible for reuse"),
        "{text}"
    );
    let restored = scratch.sr(&["test"]);
    assert_eq!(restored.status.code(), Some(0));
    assert_eq!(explain(&scratch, "conditional").get("result").text(), "realtime-clock");
    scratch.write("util/mode", "clean");
    assert_eq!(reuses(&scratch, &[]), [changed(), all.clone()]);
    scratch.write("util/unrelated", "ok");
    assert_eq!(reuses(&scratch, &[]), [all.clone(), all]);
    scratch.write("util/items/b", "");
    let changed = scratch.sr(&["--format", "json", "test"]);
    assert_eq!(changed.status.code(), Some(0));
    let stdout = String::from_utf8(changed.stdout).unwrap();
    let listing = records(&stdout, "case")
        .into_iter()
        .map(Json::parse)
        .find(|case| case.get("name").text() == "listing")
        .unwrap();
    assert_eq!(listing.get("reuse").get("recorded").text(), "pass");
    assert_eq!(listing.get("reuse").get("previous").text(), "directory-changed");
    let why = explain(&scratch, "listing");
    for field in ["recorded", "previous", "execution", "result", "verification", "input"] {
        assert_eq!(why.get(field), listing.get("reuse").get(field));
    }
    assert_eq!(explain(&scratch, "stable").get("execution").text(), "reused");
    let ambiguous = scratch.sr(&["--format", "json", "why", "reuse", "package:util"]);
    assert!(String::from_utf8(ambiguous.stdout).unwrap().contains("SR5083"));
    let capture = scratch.sr(&["test", "--no-capture", "--seed", "7", "test:stable"]);
    assert_eq!(capture.status.code(), Some(0));
    let captured = explain(&scratch, "stable");
    assert_eq!(captured.get("execution").text(), "no-capture");
    assert_eq!(captured.get("result").text(), "no-capture");
    scratch.root(&["util"], "[test]\nreuse = false\n");
    let disabled = scratch.sr(&["test", "test:listing"]);
    assert_eq!(disabled.status.code(), Some(0));
    assert_eq!(explain(&scratch, "listing").get("execution").text(), "disabled");
}

/// A listener alone is local. The system child requires a complete trace. Neither can exclude an independent pass.
#[cfg(unix)]
#[test]
fn a_clock_a_listener_and_a_child_have_independent_decisions() {
    let scratch = reuse_cases(
        "test-reuse-effects",
        r#"
#[test] fn pure() { assert_eq!(1 + 1, 2); }
#[test] fn reads_clock() { let _ = std::time::SystemTime::now(); }
#[test] fn spawns_process() { assert!(std::process::Command::new("/usr/bin/true").status().unwrap().success()); }
#[test] fn binds_socket() { let _ = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); }
"#,
    );
    let expected = |warm| {
        vec![
            ("binds_socket".to_owned(), warm),
            ("pure".to_owned(), warm),
            ("reads_clock".to_owned(), false),
            ("spawns_process".to_owned(), warm && cfg!(target_os = "linux")),
        ]
    };
    assert_eq!(reuses(&scratch, &[]), [expected(false), expected(true)]);
    let child = explain(&scratch, "spawns_process");
    let why = if cfg!(target_os = "linux") {
        "eligible"
    } else {
        "unobserved-child"
    };
    assert_eq!(child.get("result").text(), why);
    assert_eq!(
        explain(&scratch, "reads_clock").get("previous").text(),
        "realtime-clock"
    );
    for notes in ["history-v7", "launches-v7"] {
        fs::remove_dir_all(scratch.0.join("store").join(notes)).unwrap();
    }
    assert_eq!(reuses(&scratch, &[]), [expected(false), expected(true)]);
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

#[test]
fn reads_the_boot_id() {
    std::fs::read("/proc/sys/kernel/random/boot_id").unwrap();
}

#[test]
fn draws_a_uuid() {
    std::fs::read("/proc/sys/kernel/random/uuid").unwrap();
}
"#;

/// Contract (`src/sys/process/supervise.rs`): reuse holds for a static test binary. subrosa supervises the
/// first process of each case, and the exec of each image drops its vDSO, so each clock read is a call that the filter
/// sees. A case that read no realtime clock is reused on a run with no change, and a case that read it runs again. So
/// does a case that read a UUID that the kernel draws, but not one that read the ID of the boot. A new binary records
/// clean passes on its first run. Catches a static first process that writes no record, a record that marks the clock
/// or entropy of each static program, a boot ID taken for entropy, and a realtime read through the vDSO that no record
/// marks. Oracle: the fixture by hand: one case reads the realtime clock, and one draws a UUID.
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
    assert_eq!(
        [reused(), reused()],
        [
            Vec::new(),
            vec!["reads_no_clock".to_owned(), "reads_the_boot_id".to_owned()]
        ]
    );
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

/// A saved caller can quote a macro in a dependency. A same-length edit must change the first warning
/// and each replay. The source line in the primary span used to be old or empty.
#[test]
fn a_caller_quotes_the_current_macro_on_each_build_and_check() {
    let scratch = Scratch::new("quoted-macro");
    scratch.write("app/src/main.rs", "fn main() { util::read!(); }\n");
    for word in ["metres", "inches"] {
        let line = format!("    () => {{ $crate::old() }}; // {word}");
        let text = format!("#[deprecated]\npub fn old() {{}}\n#[macro_export]\nmacro_rules! read {{\n{line}\n}}\n");
        scratch.write("util/src/lib.rs", &text);
        for action in ["build", "check"] {
            for _ in 0..2 {
                let output = scratch.sr(&[action, "--format", "json"]);
                assert_eq!(output.status.code(), Some(0));
                let stdout = String::from_utf8(output.stdout).unwrap();
                let messages: Vec<_> = records(&stdout, "diagnostic").into_iter().map(Json::parse).collect();
                let mut quoted = messages
                    .iter()
                    .map(|record| record.get("message"))
                    .filter(|message| message.get("code").get("code").text() == "deprecated");
                let span = &quoted.next().unwrap().get("spans").items()[0];
                assert_eq!(span.get("text").items()[0].get("text").text(), line);
                assert_eq!(quoted.next(), None);
            }
        }
    }
}

/// The first comment edit in another worktree must keep the program. A new caller needs current source information.
/// A copy that loses the old metadata digest can leave the declaration line of E0061 empty.
/// On undo, the earlier program still has all its inputs. Selecting the refreshed archive linked it again.
#[test]
fn a_new_caller_sees_the_declaration_after_a_silent_edit() {
    let scratch = Scratch::new("later-caller");
    let first = scratch.0.parent().unwrap().join("first");
    super::store::copy_workspace(&scratch, &first, &["app/src/main.rs"]);
    let built = scratch.command(&["build"]).current_dir(first).output().unwrap();
    assert_eq!(built.status.code(), Some(0));
    let checkout = scratch.sr(&["build"]);
    assert_eq!(checkout.status.code(), Some(0));
    assert_eq!(super::summary(&checkout), "profile=dev · 0 compiled, 2 reused\n");
    let lib = fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap();
    scratch.write("util/src/lib.rs", &format!("{lib}// edited\n"));
    let edited = scratch.sr(&["build"]);
    assert_eq!(edited.status.code(), Some(0));
    assert_eq!(super::summary(&edited), "profile=dev · 1 compiled, 1 reused\n");
    let caller = fs::read_to_string(scratch.0.join("app/src/main.rs")).unwrap();
    scratch.write("app/src/main.rs", "fn main() { util::greet(23); }\n");
    let output = scratch.sr(&["build", "--format", "json"]);
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let messages: Vec<_> = records(&stdout, "diagnostic").into_iter().map(Json::parse).collect();
    let error = messages
        .iter()
        .map(|record| record.get("message"))
        .find(|message| message.get("code").get("code").text() == "E0061")
        .unwrap();
    let note = error
        .get("children")
        .items()
        .iter()
        .find(|note| note.get("message").text() == "function defined here")
        .unwrap();
    let span = &note.get("spans").items()[0];
    assert_eq!(
        span.get("text").items()[0].get("text").text(),
        "pub fn greet() -> &'static str {"
    );
    scratch.write("app/src/main.rs", &caller);
    let undo = scratch.sr(&["build"]);
    assert_eq!(undo.status.code(), Some(0));
    assert_eq!(super::summary(&undo), "profile=dev · 0 compiled, 2 reused\n");
}
