//! Coverage, sanitizers, and the fuzz crates of `sr fuzz` and `sr test`.

use super::Scratch;
use super::assignments;
use super::git;
use super::item_ends;
use super::json::Json;
use super::obligations;
use super::old_rustc;
use super::partitioned;
use super::pinned;
use super::reaped;
use super::records;
use std::fmt::Write as _;
use std::fs;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::Path;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;

/// Contract: `sr test --coverage lcov` runs the tests in the profile `coverage`, which instruments the
/// units of members only. It merges the counter files of each case process into `target/coverage/lcov.info`. The
/// report leaves out each file of `tests/` and each `tests.rs`, and a binary that a test runs adds its counts. The
/// coverage run takes the dependency unit of `sr test`, and a later `sr test` compiles nothing, so a normal unit keeps
/// its key. `--coverage json --coverage html` writes the other reports from the same merge, and a profile that
/// instruments nothing is SR4026, also one that a lock domain names. Beside covered tests, SR4034 names the package of
/// such a domain. A run in the profile `coverage` runs no doctest, and so leaves no counter file in the
/// package. Each path of a report takes the separator of the host, and the html report removes the new directory of
/// an ended operation. On Unix the store path holds a `"` and a `\`, which
/// the response file of each tool escapes.
/// Catches counters lost across case processes, an instrumented dependency (its file appears), and a test file in the
/// report. It also catches a `CARGO_BIN_EXE_<name>` binary missing from the objects (its `main` goes), and coverage
/// that changes the key of a normal unit or of a dependency. Oracle: the lcov of cargo-llvm-cov 0.9.1 on the Cargo twin
/// of the fixture with the pinned toolchain ([`COVERED_LCOV`]), reviewed against the cases by hand. `classify` runs
/// four times: `negative`, `zero`, `positive`, and the binary with one argument. Its `zero` arm runs once, and
/// `never_called` never runs. The five compiles are the library, its test harness, the binary, its test harness, and
/// the test crate `it`.
#[test]
fn a_coverage_run_writes_the_lcov_of_cargo_llvm_cov() {
    let scratch = Scratch::new("coverage");
    let root = format!(
        "[workspace]\nmembers = [\"app\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\nedition = \"2021\"\ntest-layout = \"cargo\"\n\n[deps]\ndep = { path = \"../../dep\" }\n",
    );
    scratch.write(
        "../dep/Cargo.toml",
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    scratch.write(
        "../dep/src/lib.rs",
        "pub fn pick(b: bool) -> u8 {\n    if b { 1 } else { 2 }\n}\n",
    );
    scratch.write("app/src/lib.rs", COVERED_LIBRARY);
    scratch.write(
        "app/src/tests.rs",
        "#[test]\nfn zero() {\n    assert_eq!(super::classify(0), \"zero\");\n}\n",
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    let word = app::classify(std::env::args().count() as i32);\n    println!(\"{word}\");\n}\n",
    );
    scratch.write("app/tests/it.rs", COVERED_TESTS);
    let store = scratch.0.join(if cfg!(unix) { "st\"o\\re" } else { "store" });
    let store = format!("store={}", store.display());
    let sr = |args: &[&str]| scratch.sr(&[&["--set", store.as_str()][..], args].concat());
    let json = |args: &[&str]| -> Vec<Json> {
        let output = sr(&[args, &["--format", "json"]].concat());
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(Json::parse)
            .collect()
    };
    let compiled = |records: &[Json]| {
        let build = records
            .iter()
            .find(|record| record.get("type").text() == "build")
            .unwrap();
        match build.get("compiled") {
            Json::Number(compiled) => *compiled,
            other => panic!("{other:?}"),
        }
    };
    let doctests = |records: &[Json]| {
        (records.iter())
            .filter(|record| record.get("type").text() == "test" && record.get("harness").text() == "doctest")
            .count()
    };
    assert_eq!(doctests(&json(&["test"])), 1);
    let covered = json(&["test", "--coverage", "lcov"]);
    assert_eq!(compiled(&covered), 5);
    let lcov = fs::read_to_string(scratch.0.join("target/coverage/lcov.info")).unwrap();
    let separator = std::path::MAIN_SEPARATOR;
    let host = COVERED_LCOV.replace("SF:app/src/", &format!("SF:app{separator}src{separator}"));
    assert_eq!(lcov_records(&lcov), lcov_records(&host));
    let summary = covered
        .iter()
        .find(|record| record.get("type").text() == "coverage")
        .unwrap();
    assert_eq!(
        (summary.get("lines").get("covered"), summary.get("lines").get("count")),
        (&Json::Number(COVERED_LINES[0]), &Json::Number(COVERED_LINES[1]))
    );
    assert_eq!(summary.get("reports").texts(), ["target/coverage/lcov.info"]);
    assert_eq!(compiled(&json(&["test"])), 0);
    assert_eq!(doctests(&json(&["test", "--profile", "coverage"])), 0);
    let mut package: Vec<_> = (fs::read_dir(scratch.0.join("app")).unwrap())
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    package.sort();
    assert_eq!(package, ["src", "subrosa.toml", "tests"]);
    // An operation that a kill ended inside llvm-cov left its new directory, which the next html report removes.
    fs::create_dir_all(scratch.0.join("target/coverage/.html-ended")).unwrap();
    let reports = json(&["test", "--coverage", "json", "--coverage", "html"]);
    assert!(!scratch.0.join("target/coverage/.html-ended").exists());
    assert_eq!(compiled(&reports), 0);
    let summary = reports
        .iter()
        .find(|record| record.get("type").text() == "coverage")
        .unwrap();
    assert_eq!(
        summary.get("reports").texts(),
        ["target/coverage/coverage.json", "target/coverage/html"]
    );
    // The export holds percents, which the reader of the tests does not read, so the totals compare as text.
    let exported = fs::read_to_string(scratch.0.join("target/coverage/coverage.json")).unwrap();
    let [covered, count] = COVERED_LINES;
    let totals = format!("\"totals\":{{\"lines\":{{\"count\":{count},\"covered\":{covered},");
    assert!(exported.contains(&totals), "{exported}");
    let index = fs::read_to_string(scratch.0.join("target/coverage/html/index.html")).unwrap();
    assert!(
        ["lib.rs", "main.rs"]
            .iter()
            .all(|source| index.contains(&format!("app{separator}src{separator}{source}")))
            && !index.contains("tests"),
        "{index}"
    );
    let refused = sr(&["test", "--coverage", "lcov", "--release"]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        refused.status.code() == Some(1) && stderr.contains("error[SR4026]: the profile `release` instruments no unit"),
        "{stderr}"
    );
    // The profile of a lock domain replaces that of the command, so the tests of the domain have no counters.
    let root = root.replace("[\"app\"]", "[\"app\", \"tool\"]");
    scratch.write(
        "subrosa.toml",
        &format!("{root}\n[domains.tool]\nmembers = [\"tool\"]\nprofile = \"release\"\n"),
    );
    scratch.write("tool/subrosa.toml", "[package]\nname = \"tool\"\n");
    scratch.write("tool/src/lib.rs", "#[test]\nfn runs() {}\n");
    let both = String::from_utf8(sr(&["test", "--coverage", "lcov"]).stderr).unwrap();
    let alone = String::from_utf8(sr(&["test", "-p", "tool", "--coverage", "lcov"]).stderr).unwrap();
    assert!(
        both.contains("warning[SR4034]: the report holds no coverage of the tests of `tool`")
            && both.contains("`[domains.tool]` builds them in the profile `release`"),
        "{both}"
    );
    assert!(
        alone.contains("error[SR4026]: the profile `release` instruments no unit for coverage")
            && alone.contains("`[domains.tool]` names this profile"),
        "{alone}"
    );
}

/// Contract: `sr test --sanitize address` builds each unit of the target role with `-Zsanitizer=address`, and no host
/// unit. A build-script run gets `CARGO_CFG_SANITIZE=address` and the flag in `CARGO_ENCODED_RUSTFLAGS`. Each run of a
/// test binary keeps the environment of subrosa, so ASan reports a read past a heap buffer in a path dependency, and
/// the test fails. A run with a seed runs the test under the tracer, and ASan reports the same overflow. The command
/// that SR5077 gives builds the same binary with `--sanitize address`, and it names the seed of a traced run. The same
/// test passes without the mode. A build toolchain that is a nightly serves the `nightly` role. A doctest of the
/// sanitized library takes the flag, so it links the library. Catches a dependency class with no flag (the overflow is
/// in the dependency), a host unit with the flag (its build script would link no ASan runtime), a build script that
/// sees no sanitizer, a test binary that cannot load the ASan runtime, a tracer that ends a process of ASan, and a
/// doctest with no flag, which does not link. Oracle: the report of ASan, and the rules by hand. The pinned toolchain
/// is a nightly.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn address_sanitizer_finds_a_heap_overflow_in_a_dependency() {
    let scratch = Scratch::new("sanitize");
    let root = format!(
        "[workspace]\nmembers = [\"app\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\nedition = \"2021\"\n\n[deps]\ndep = { path = \"../../dep\" }\n",
    );
    scratch.write(
        "app/src/lib.rs",
        "/// ```\n/// assert_eq!(app::two(), 2);\n/// ```\npub fn two() -> u8 {\n    2\n}\n\n\
         #[cfg(test)]\nmod tests {\n    #[test]\n    fn reads() {\n        \
         std::hint::black_box(dep::past_the_end(std::hint::black_box(8)));\n    }\n}\n",
    );
    scratch.write(
        "../dep/Cargo.toml",
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    scratch.write("../dep/build.rs", "fn main() {}\n");
    fs::remove_file(scratch.0.join("app/src/main.rs")).unwrap();
    scratch.write(
        "../dep/src/lib.rs",
        "pub fn past_the_end(len: usize) -> u8 {\n    let bytes = vec![1u8; len];\n    \
         unsafe { *bytes.as_ptr().add(len) }\n}\n",
    );
    let output = scratch.sr(&["test"]);
    assert_eq!(output.status.code(), Some(0));
    let plan = scratch.sr(&["build", "--sanitize", "address", "--plan", "--format", "json"]);
    assert_eq!(plan.status.code(), Some(0));
    let records: Vec<Json> = (String::from_utf8(plan.stdout).unwrap().lines())
        .map(Json::parse)
        .collect();
    let typed = |kind: &'static str| records.iter().filter(move |record| record.get("type").text() == kind);
    let units: Vec<&Json> = typed("unit").collect();
    let flag = "-Zsanitizer=address";
    // Each compile takes the flag when its unit runs on the target, and the build script of `dep` does not.
    let compiles: Vec<([&str; 3], bool)> = (typed("action").filter(|action| action.get("run") == &Json::Bool(false)))
        .map(|action| {
            let Json::Number(unit) = action.get("unit") else {
                panic!("{action:?}")
            };
            let unit = units[usize::try_from(*unit).unwrap()];
            let named = ["package", "kind", "role"].map(|key| unit.get(key).text());
            (named, action.get("args").texts().contains(&flag))
        })
        .collect();
    assert!(
        compiles
            .iter()
            .all(|&([_, _, role], sanitized)| sanitized == (role == "target"))
            && compiles.iter().any(|&(named, _)| named == ["dep", "build", "host"])
            && compiles.iter().any(|&(named, _)| named == ["dep", "lib", "target"]),
        "{compiles:?}"
    );
    let run = typed("action")
        .find(|action| action.get("run") == &Json::Bool(true))
        .unwrap();
    let variable = |name: &str| {
        (run.get("env").items().iter())
            .find(|pair| pair.items()[0].text() == name)
            .map(|pair| pair.items()[1].text().to_owned())
    };
    assert_eq!(variable("CARGO_CFG_SANITIZE").as_deref(), Some("address"));
    assert!(variable("CARGO_ENCODED_RUSTFLAGS").is_some_and(|flags| flags.split('\u{1f}').any(|each| each == flag)));
    // The failure of a sanitized case gives the command that replays its seed.
    let sanitized = scratch.sr(&["test", "--sanitize", "address", "--seed", "1"]);
    let shown = format!(
        "{}{}",
        String::from_utf8_lossy(&sanitized.stdout),
        String::from_utf8_lossy(&sanitized.stderr)
    );
    let replay = "help: run it again with `sr test -p app --sanitize address crate:app kind:lib test:tests::reads --seed 0000000000000001`";
    assert!(
        sanitized.status.code() == Some(1)
            && shown.contains("ERROR: AddressSanitizer: heap-buffer-overflow")
            && shown.contains(replay),
        "{shown}"
    );
    // The doctest links the sanitized library, so it passes.
    let records = scratch.sr(&["test", "--sanitize", "address", "--format", "json"]);
    let doctest = (String::from_utf8(records.stdout).unwrap().lines())
        .map(Json::parse)
        .find(|record| record.get("type").text() == "test" && record.get("harness").text() == "doctest")
        .unwrap();
    assert_eq!(doctest.get("status").text(), "exit 0", "{doctest:?}");
}

/// Contract: a request with a sanitizer in a stable project records
/// `[toolchain.nightly]` once, from the channel manifest of the input `nightly` in the dist. `sr lock` reads no dist
/// for the role, `--locked` with no record is SR6008, and a later request reads no dist. A machine key that names a
/// stable sysroot for the record is SR2007. A nightly `channel` serves the role, and the lock then holds no such record.
/// Catches a lock that acquires the record without a sanitizer, a record that each request reads again, a stable
/// compiler in the role, and a second record beside a nightly build toolchain. Oracle: the fixture manifest, with its
/// SHA-256 from `shasum -a 256`.
#[test]
fn the_nightly_role_records_once() {
    let scratch = Scratch::new("nightly-role");
    scratch.write("subrosa.toml", "[package]\nname = \"app\"\nedition = \"2021\"\n");
    scratch.write("src/lib.rs", "");
    let fixture = crate::support::scratch::root().join("tests/fixtures/dist/2026-10-15");
    for name in ["channel-rust-nightly.toml", "channel-rust-nightly.toml.sha256"] {
        scratch.write(
            &format!("dist/{name}"),
            &fs::read_to_string(fixture.join(name)).unwrap(),
        );
    }
    // The build toolchain is local, so only the role reads the dist. The record of the fixture names the toolchain
    // `nightly-2026-10-15`, which the pinned sysroot serves, whatever the pin.
    let stable = format!("toolchains.stable={}", pinned::sysroot());
    let dated = format!("toolchains.nightly-2026-10-15={}", pinned::sysroot());
    let dist = format!("dist={}", scratch.0.join("dist").display());
    let keys = ["--set", stable.as_str(), "--set", dated.as_str()];
    let sr = |args: &[&str]| scratch.sr(&[&keys[..], &["--set", dist.as_str()], args].concat());
    let sanitized = ["build", "--sanitize", "address", "--plan"];
    let lock = || fs::read_to_string(scratch.0.join("subrosa.lock")).unwrap();
    let stderr = |output: &Output| String::from_utf8_lossy(&output.stderr).into_owned();
    let locked = sr(&["lock"]);
    assert_eq!(locked.status.code(), Some(0), "{}", stderr(&locked));
    assert!(!lock().contains("[toolchain.nightly]"), "{}", lock());
    let refused = sr(&[&sanitized[..], &["--locked"]].concat());
    assert!(
        refused.status.code() == Some(1)
            && stderr(&refused).contains("error[SR6008]")
            && stderr(&refused).contains("changed: the toolchain of the `nightly` role (`nightly`)"),
        "{}",
        stderr(&refused)
    );
    let recorded = sr(&sanitized[..3]);
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
    let record = "\n[toolchain.nightly]\nchannel = \"nightly\"\nrelease = \"1.101.0-nightly\"\ndate = \"2026-10-15\"\n\
                  commit = \"7df81381d027710708209f36b98d11b1c88f8d2e\"\n\
                  manifest = \"sha256:dca34741bcb5126567588eedd15432d8605928b0e6183447bac61a21be0a7b24\"\n";
    let held = lock();
    assert!(held.contains(record), "{held}");
    let replay = scratch.sr(&[&keys[..], &["--set", "dist="], &sanitized, &["--locked"]].concat());
    assert_eq!(replay.status.code(), Some(0), "{}", stderr(&replay));
    assert_eq!(lock(), held);
    let (release, old) = old_rustc();
    let named = format!("toolchains.nightly-2026-10-15={old}");
    let stale = sr(&[&["--set", named.as_str()][..], &sanitized].concat());
    let message = format!("error[SR2007]: the toolchain `nightly-2026-10-15` is rustc {release}, not a nightly");
    assert!(stderr(&stale).contains(&message), "{}", stderr(&stale));
    for channel in [pinned::channel(), "nightly"] {
        let channel = format!("[toolchain]\nchannel = \"{channel}\"\n");
        scratch.write(
            "subrosa.toml",
            &format!("[package]\nname = \"app\"\nedition = \"2021\"\n\n{channel}"),
        );
        let nightly = sr(&sanitized[..3]);
        assert_eq!(nightly.status.code(), Some(0), "{}", stderr(&nightly));
        assert!(!lock().contains("[toolchain.nightly]"), "{}", lock());
    }
    let build = record.replace("toolchain.nightly", "toolchain.build");
    assert!(lock().contains(&build), "{}", lock());
}

/// Contract: a target that the toolchain refuses for the sanitizer is SR2008 before any
/// compile. The error names the sanitizer and the target, and its note gives the line of rustc. No sanitizer works
/// with the static libc of a musl target, on each host. Catches a compile that starts before the probe of the target,
/// and a probe without the sanitizer. Oracle: `rustc --print cfg --target x86_64-unknown-linux-musl
/// -Zsanitizer=address` of the pinned nightly.
#[test]
fn a_refused_sanitizer_stops_before_a_compile() {
    let scratch = Scratch::new("refused-sanitizer");
    let manifest = format!(
        "[package]\nname = \"app\"\nedition = \"2021\"\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &manifest);
    scratch.write("src/lib.rs", "");
    let refused = scratch.sr(&[
        "build",
        "--sanitize",
        "address",
        "--target",
        "x86_64-unknown-linux-musl",
    ]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        refused.status.code() == Some(1)
            && stderr.contains(
                "error[SR2008]: the toolchain refuses the sanitizer `address` for `x86_64-unknown-linux-musl`"
            )
            && stderr.contains("sanitizer is incompatible with statically linked libc"),
        "{stderr}"
    );
    // The command can prepare the output directory before it reads its inputs. A refusal leaves it with no entry.
    let outputs = fs::read_dir(scratch.0.join("target")).map_or(0, Iterator::count);
    assert_eq!(outputs, 0);
}

/// The library of the coverage fixture: a branch of three arms, a generic, a call of a dependency, a function that no
/// test runs, and the doctest of a constant, which has no code. The doctest comes last, so each line above keeps its
/// number.
const COVERED_LIBRARY: &str = "pub fn classify(n: i32) -> &'static str {\n    if n < 0 {\n        \"negative\"\n    } \
                               else if n == 0 {\n        \"zero\"\n    } else {\n        \"positive\"\n    }\n}\n\n\
                               pub fn generic<T: std::fmt::Debug>(t: T) -> String {\n    format!(\"{t:?}\")\n}\n\n\
                               pub fn uses_dep(b: bool) -> u8 {\n    dep::pick(b) + 1\n}\n\n\
                               pub fn never_called() -> u32 {\n    7\n}\n\n#[cfg(test)]\nmod tests;\n\n#[cfg(test)]\n\
                               mod inline {\n    #[test]\n    fn negative() {\n        \
                               assert_eq!(super::classify(-1), \"negative\");\n    }\n}\n\n\
                               /// ```\n/// assert_eq!(app::LIMIT, 3);\n/// ```\npub const LIMIT: u8 = 3;\n";

/// The test crate `it` of the coverage fixture.
const COVERED_TESTS: &str = "#[test]\nfn positive() {\n    assert_eq!(app::classify(5), \"positive\");\n}\n\n\
                             #[test]\nfn the_binary_runs() {\n    \
                             let out = std::process::Command::new(env!(\"CARGO_BIN_EXE_app\")).output().unwrap();\n    \
                             assert_eq!(out.stdout, b\"positive\\n\");\n}\n\n\
                             #[test]\nfn generic_and_dep() {\n    assert_eq!(app::generic(3u8), \"3\");\n    \
                             assert_eq!(app::uses_dep(true), 2);\n}\n";

/// The covered lines and the lines with code of [`COVERED_LCOV`].
const COVERED_LINES: [u64; 2] = [19, 23];

/// The lcov of cargo-llvm-cov 0.9.1 on the Cargo twin of the coverage fixture with the pinned toolchain. Each path is
/// relative to the root, and no symbol holds its crate hash. Each object of `cargo test` names its own copy of a
/// function. The objects are the test harnesses of the library and of the binary, the binary, and the test crate `it`.
const COVERED_LCOV: &str = "SF:app/src/lib.rs\n\
                            FN:19,_RNvCs_3app12never_called\n\
                            FN:1,_RNvCs_3app8classify\n\
                            FN:15,_RNvCs_3app8uses_dep\n\
                            FN:11,_RINvCs_3app7genericpEB2_\n\
                            FN:11,_RINvCs_3app7generichECs_2it\n\
                            FN:1,_RNvCs_3app8classify\n\
                            FN:11,_RINvCs_3app7genericpEB2_\n\
                            FN:19,_RNvCs_3app12never_called\n\
                            FN:15,_RNvCs_3app8uses_dep\n\
                            FN:29,_RNvNtCs_3app6inlines_8negative\n\
                            FNDA:0,_RNvCs_3app12never_called\n\
                            FNDA:2,_RNvCs_3app8classify\n\
                            FNDA:1,_RNvCs_3app8uses_dep\n\
                            FNDA:0,_RINvCs_3app7genericpEB2_\n\
                            FNDA:1,_RINvCs_3app7generichECs_2it\n\
                            FNDA:2,_RNvCs_3app8classify\n\
                            FNDA:0,_RINvCs_3app7genericpEB2_\n\
                            FNDA:0,_RNvCs_3app12never_called\n\
                            FNDA:0,_RNvCs_3app8uses_dep\n\
                            FNDA:1,_RNvNtCs_3app6inlines_8negative\n\
                            FNF:5\n\
                            FNH:4\n\
                            DA:1,4\n\
                            DA:2,4\n\
                            DA:3,1\n\
                            DA:4,3\n\
                            DA:5,1\n\
                            DA:7,2\n\
                            DA:9,4\n\
                            DA:11,1\n\
                            DA:12,1\n\
                            DA:13,1\n\
                            DA:15,1\n\
                            DA:16,1\n\
                            DA:17,1\n\
                            DA:19,0\n\
                            DA:20,0\n\
                            DA:21,0\n\
                            DA:29,1\n\
                            DA:30,1\n\
                            DA:31,1\n\
                            BRF:0\n\
                            BRH:0\n\
                            LF:19\n\
                            LH:15\n\
                            end_of_record\n\
                            SF:app/src/main.rs\n\
                            FN:1,_RNvCs_3app4main\n\
                            FN:1,_RNvCs_3app4main\n\
                            FNDA:1,_RNvCs_3app4main\n\
                            FNDA:0,_RNvCs_3app4main\n\
                            FNF:1\n\
                            FNH:1\n\
                            DA:1,1\n\
                            DA:2,1\n\
                            DA:3,1\n\
                            DA:4,1\n\
                            BRF:0\n\
                            BRH:0\n\
                            LF:4\n\
                            LH:4\n\
                            end_of_record\n";

/// The records of the lcov report `lcov`, each as its sorted lines, in sorted order. Each crate hash of a symbol
/// (`Cs<hash>_`) is removed, so two builds of one source with other `-C metadata` compare equal.
fn lcov_records(lcov: &str) -> Vec<Vec<String>> {
    let mut records: Vec<Vec<String>> = (lcov.split("end_of_record\n"))
        .filter(|record| !record.trim().is_empty())
        .map(|record| {
            let mut lines: Vec<String> = record.lines().map(unhashed).collect();
            lines.sort();
            lines
        })
        .collect();
    records.sort();
    records
}

/// `line` with no crate hash in a symbol of v0 mangling: each `Cs<base62>_` is `Cs_`.
fn unhashed(line: &str) -> String {
    let mut pieces = line.split("Cs");
    let mut out = pieces.next().unwrap_or_default().to_owned();
    for piece in pieces {
        out.push_str("Cs");
        let rest = piece.trim_start_matches(|c: char| c.is_ascii_alphanumeric());
        out.push_str(if rest.len() < piece.len() && rest.starts_with('_') {
            rest
        } else {
            piece
        });
    }
    out
}

/// A program that takes the mode of libFuzzer for files. It writes each line as libFuzzer of libfuzzer-sys 0.4.13 does.
/// Each argument that starts with `-` is a flag, and each other one an input, in
/// the order of the arguments. The start of each input chooses what its target does:
/// - `crash` fails as a panic fails, and so does `flaky` in the first process that runs it.
/// - `hang` runs past the timeout of `-timeout=<s>`, as libFuzzer stops it. With no such flag, it passes.
/// - `glue` writes `x` with no line end, so the `Executed` line of libFuzzer follows it on one line.
/// - `unknown` writes `Running: elsewhere`, `twice` writes the `Executed` line of its input, and `cut` ends the process
///   in the middle of that line.
/// - `early`, as the first input, ends the process before any input runs.
///
/// Each process appends a line to the file of `RUNS` and `.<crate>`: its count of inputs, then each flag. A first input
/// that is a directory starts a campaign (`campaign`), and `-merge=1` starts a merge (`merge`).
const LIBFUZZER: &str = r#"use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (flags, inputs): (Vec<String>, Vec<String>) = args.iter().cloned().partition(|arg| arg.starts_with('-'));
    let runs = std::env::var("RUNS").ok().map(|runs| format!("{runs}.{}", env!("CARGO_CRATE_NAME")));
    if flags.iter().any(|flag| flag == "-merge=1") {
        merge(&args, &inputs, runs.as_deref());
        return;
    }
    if inputs.first().is_some_and(|input| std::path::Path::new(input).is_dir()) {
        campaign(&args, &flags, (&inputs[0], &inputs[1..]), runs.as_deref());
        return;
    }
    if let Some(runs) = &runs {
        let line: Vec<String> = std::iter::once(inputs.len().to_string()).chain(flags.iter().cloned()).collect();
        append(runs, &line.join(" "));
    }
    let timeout = flags.iter().find_map(|flag| flag.strip_prefix("-timeout="));
    if inputs.first().is_some_and(|path| std::fs::read(path).unwrap().starts_with(b"early")) {
        std::process::exit(1);
    }
    let mut linger = false;
    for path in &inputs {
        // The probes of 2026-11-10 (reference Mac) and 2026-11-11 (aws-windows-x64), libfuzzer-sys 0.4.13:
        // `Running: corpus/t/seed1` before each input.
        eprintln!("Running: {path}");
        let input = std::fs::read(path).unwrap();
        linger |= input.starts_with(b"linger");
        let flaky = input.starts_with(b"flaky")
            && runs.as_ref().is_some_and(|runs| {
                let mark = format!("{runs}.flaky");
                std::fs::OpenOptions::new().write(true).create_new(true).open(mark).is_ok()
            });
        if input.starts_with(b"crash") || flaky {
            // The same probes: a panic ends the process after its `Running` line, with no `Executed` line. It exits
            // with 77 on the Mac (2026-11-10), and aborts with -1073740791 on Windows (2026-11-11).
            if cfg!(windows) {
                std::process::abort();
            }
            std::process::exit(77);
        }
        if let Some(timeout) = timeout.filter(|_| input.starts_with(b"hang")) {
            // The probe of 2026-11-11 (reference Mac, libfuzzer-sys 0.4.13, the `cfg` target of `fuzz/` with a planted
            // wait): the alarm of `-timeout` ends the process with 70, after these lines and with no `Executed` line.
            // libFuzzer names its process ID where this names 1.
            eprintln!("ALARM: working on the last Unit for {timeout} seconds");
            eprintln!("       and the timeout value is {timeout} (use -timeout=N to change)");
            eprintln!("==1== ERROR: libFuzzer: timeout after {timeout} seconds");
            eprintln!("SUMMARY: libFuzzer: timeout");
            std::process::exit(70);
        }
        if input.starts_with(b"glue") {
            eprint!("x");
        }
        if input.starts_with(b"unknown") {
            eprintln!("Running: elsewhere");
        }
        if input.starts_with(b"twice") {
            eprintln!("Executed {path} in 0 ms");
        }
        if input.starts_with(b"cut") {
            eprint!("Executed {path}");
            std::process::exit(77);
        }
        // The same probes: `Executed corpus/t/seed1 in 0 ms` after each input that ended.
        eprintln!("Executed {path} in 0 ms");
    }
    // The real process could hang after the last input. Hold this fixture past the supervisor's deadline.
    if linger {
        std::thread::sleep(std::time::Duration::from_secs(300));
    }
}

/// A merge of libFuzzer with the arguments `args`, `-merge=1 <out> <dir>...` in `dirs`. It lists each file below the
/// other directories, as libFuzzer lists them: it enters no directory whose name starts with `.`. It copies into `out`
/// the shortest input of each first byte of those files, the first of a length in the order of the directories and then
/// of the paths, so a first byte stands for the coverage of an input. It names each copy by the hex of its bytes, where
/// libFuzzer names it by their SHA-1. An input that starts with `!` fails: it goes to `crash-<hex>` at the prefix of
/// `-artifact_prefix`, and the merge goes on and exits with 0, as libFuzzer does (probe of 2026-11-12). It appends its
/// arguments to `runs`. With `FAIL=<crate>`, it ends with 1 and copies nothing. With `LATE=<crate>`, it writes the file
/// `late` into the first directory after `out` once it has the list.
fn merge(args: &[String], dirs: &[String], runs: Option<&str>) {
    if let Some(runs) = runs {
        append(runs, &args.join(" "));
    }
    let named = |var: &str| std::env::var(var).is_ok_and(|krate| krate == env!("CARGO_CRATE_NAME"));
    if named("FAIL") {
        std::process::exit(1);
    }
    let prefix = args.iter().find_map(|arg| arg.strip_prefix("-artifact_prefix=")).unwrap_or_default();
    let mut inputs = Vec::new();
    for dir in &dirs[1..] {
        let (mut files, mut walked) = (Vec::new(), vec![std::path::PathBuf::from(dir)]);
        while let Some(dir) = walked.pop() {
            for path in std::fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().path()) {
                let hidden = path.file_name().unwrap().as_encoded_bytes().starts_with(b".");
                match path.is_dir() {
                    true if !hidden => walked.push(path),
                    true => {}
                    false => files.push(path),
                }
            }
        }
        files.sort();
        inputs.extend(files);
    }
    if named("LATE") {
        std::fs::write(format!("{}/late", dirs[1]), "late").unwrap();
    }
    let mut kept: std::collections::BTreeMap<u8, Vec<u8>> = std::collections::BTreeMap::new();
    for input in inputs.iter().map(|path| std::fs::read(path).unwrap()) {
        let hex: String = input.iter().map(|byte| format!("{byte:02x}")).collect();
        match input.first().copied() {
            None => {}
            Some(b'!') => std::fs::write(format!("{prefix}crash-{hex}"), &input).unwrap(),
            Some(first) => {
                if kept.get(&first).is_none_or(|held| input.len() < held.len()) {
                    kept.insert(first, input);
                }
            }
        }
    }
    for input in kept.values() {
        let hex: String = input.iter().map(|byte| format!("{byte:02x}")).collect();
        std::fs::write(format!("{}/{hex}", dirs[0]), input).unwrap();
    }
}

/// A campaign of libFuzzer with the arguments `args`, whose scratch corpus is the directory `scratch`. It appends a line
/// to `runs`: each argument, then `|` and each file of the scratch corpus. It adds one input to the scratch corpus. With
/// `TOGETHER=<n>`, it ends with 1 unless `n` campaigns run at once: it waits up to 60 s for a mark of each one in the
/// directory of `RUNS` and `.together`. A file of a corpus after the scratch corpus that starts with `crash` crashes the
/// campaign: it is written to the artifact prefix as `crash-<hex of its bytes>`. With `FAIL=<crate>`, the campaign of
/// that crate ends with 1 after its seed and the slow units, as libFuzzer ends at an error of its own. An input that
/// starts with `slow` is written as `slow-unit-<hex>`, and one that starts with `timeout` as `timeout-<hex>`, which
/// ends the campaign with 70. With `CHATTY=<crate>`, the target of that crate prints 2 MiB to standard output, in lines
/// of 1 KiB.
fn campaign(args: &[String], flags: &[String], (scratch, corpora): (&str, &[String]), runs: Option<&str>) {
    let flag = |name: &str| flags.iter().find_map(|flag| flag.strip_prefix(name));
    let mut held: Vec<String> = (std::fs::read_dir(scratch).unwrap())
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    held.sort();
    if let Some(runs) = runs {
        append(runs, &format!("{} | {}", args.join(" "), held.join(" ")));
    }
    // The probe of 2026-11-11 (reference Mac, libfuzzer-sys 0.4.13, the `cfg` target of `fuzz/`): the seed of `-seed`,
    // else one of libFuzzer, on a line of its own at the start.
    eprintln!("INFO: Seed: {}", flag("-seed=").unwrap_or("3596577115"));
    let inputs: Vec<Vec<u8>> = (corpora.iter())
        .flat_map(|dir| std::fs::read_dir(dir).unwrap())
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .map(|path| std::fs::read(path).unwrap())
        .collect();
    let prefix = flag("-artifact_prefix=").unwrap();
    let found = |kind: &str, input: &[u8]| {
        let hex: String = input.iter().map(|byte| format!("{byte:02x}")).collect();
        std::fs::write(format!("{prefix}{kind}-{hex}"), input).unwrap();
        format!("{prefix}{kind}-{hex}")
    };
    // libFuzzer writes a slow unit and goes on. An input that starts with `slow` is one.
    for input in inputs.iter().filter(|input| input.starts_with(b"slow")) {
        found("slow-unit", input);
    }
    if std::env::var("FAIL").is_ok_and(|krate| krate == env!("CARGO_CRATE_NAME")) {
        std::process::exit(1);
    }
    if let (Ok(runs), Ok(together)) = (std::env::var("RUNS"), std::env::var("TOGETHER")) {
        let marks = format!("{runs}.together");
        std::fs::create_dir_all(&marks).unwrap();
        std::fs::write(format!("{marks}/{}", env!("CARGO_CRATE_NAME")), "").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while std::fs::read_dir(&marks).unwrap().count() < together.parse().unwrap() {
            if std::time::Instant::now() > deadline {
                eprintln!("no other campaign ran at once");
                std::process::exit(1);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    std::fs::write(format!("{scratch}/new-{}", held.len() + 1), "new").unwrap();
    if std::env::var("CHATTY").is_ok_and(|krate| krate == env!("CARGO_CRATE_NAME")) {
        let line = format!("{}\n", "x".repeat(1023));
        std::io::stdout().lock().write_all(line.repeat(2048).as_bytes()).unwrap();
    }
    let crash = inputs.iter().find(|input| input.starts_with(b"crash"));
    if let Some(input) = crash {
        // The same probe: a crash prints these lines, writes the input to the prefix, and the final stats follow.
        let written = found("crash", input);
        eprintln!("==1== ERROR: libFuzzer: deadly signal");
        eprintln!("SUMMARY: libFuzzer: deadly signal");
        eprintln!("artifact_prefix='{prefix}'; Test unit written to {written}");
    }
    // An input that starts with `timeout` ends the campaign as the alarm of `-timeout` does: exit 70.
    let timeout = inputs.iter().find(|input| input.starts_with(b"timeout"));
    if let Some(input) = timeout {
        let written = found("timeout", input);
        eprintln!("==1== ERROR: libFuzzer: timeout after 1200 seconds");
        eprintln!("SUMMARY: libFuzzer: timeout");
        eprintln!("artifact_prefix='{prefix}'; Test unit written to {written}");
    }
    // The same probe: `-print_final_stats=1` prints these lines at the end, each count after spaces.
    if flag("-print_final_stats=") == Some("1") {
        eprintln!("stat::number_of_executed_units: {}", flag("-runs=").unwrap_or("1000"));
        eprintln!("stat::average_exec_per_sec:     1000");
        eprintln!("stat::new_units_added:          1");
        eprintln!("stat::slowest_unit_time_sec:    0");
        eprintln!("stat::peak_rss_mb:              30");
    }
    // The same probe: a crash in a campaign exits with 77.
    if crash.is_some() {
        std::process::exit(77);
    }
    if timeout.is_some() {
        std::process::exit(70);
    }
}

/// Appends `line` and a line feed to the file `runs` in one write, so that the lines of processes that run at once stay
/// whole.
fn append(runs: &str, line: &str) {
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(runs).unwrap();
    file.write_all(format!("{line}\n").as_bytes()).unwrap();
}
"#;

/// The output of `command`. A run that does not end in 300 s is killed, and the test fails, so it holds no build slot.
pub(super) fn bounded(command: &mut Command) -> Output {
    use std::io::Read as _;
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let drain = |mut pipe: Box<dyn std::io::Read + Send>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes).unwrap();
            bytes
        })
    };
    let stdout = drain(Box::new(child.stdout.take().unwrap()));
    let stderr = drain(Box::new(child.stderr.take().unwrap()));
    let status = exit_of(child, format_args!("{command:?}"));
    let (stdout, stderr) = (stdout.join().unwrap(), stderr.join().unwrap());
    eprintln!("{command:?}: {status}\nstderr:\n{}", String::from_utf8_lossy(&stderr));
    Output { status, stdout, stderr }
}

/// The exit status of `child`, which a failure names `what`. A child that does not end in 300 s is killed, and the test
/// fails, so a wait that cannot end holds no build slot.
pub(super) fn exit_of(child: std::process::Child, what: impl std::fmt::Display) -> std::process::ExitStatus {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    let mut child = reaped::Reaped(Some(child));
    let running = child.0.as_mut().unwrap();
    loop {
        if let Some(status) = running.try_wait().unwrap() {
            child.0 = None;
            return status;
        }
        assert!(std::time::Instant::now() < deadline, "{what} did not end in 300 s");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// The workspace of [`Scratch::new`] whose `app` holds the fuzz crate of each name of `crates`, each a [`LIBFUZZER`],
/// with the inputs `corpus` of the first one, each by its name and its bytes, and with a test in `util`.
fn fuzzed(name: &str, crates: &[&str], corpus: &[(&str, &str)]) -> Scratch {
    let scratch = Scratch::new(name);
    let util = "pub fn greet() -> &'static str {\n    \"hi\"\n}\n\n#[test]\nfn greets() {}\n";
    scratch.write("util/src/lib.rs", util);
    let mut manifest = "[package]\nname = \"app\"\n\n[deps]\nutil = true\n".to_owned();
    for krate in crates {
        writeln!(
            manifest,
            "\n[crates.{krate}]\nkind = \"fuzz\"\npath = \"fuzz/{krate}.rs\""
        )
        .unwrap();
        scratch.write(&format!("app/fuzz/{krate}.rs"), LIBFUZZER);
    }
    scratch.write("app/subrosa.toml", &manifest);
    for (input, bytes) in corpus {
        scratch.write(&format!("app/corpus/{}/{input}", crates[0]), bytes);
    }
    scratch
}

/// A run of `sr --format json <args>` in `scratch`, with the file of `RUNS` beside the workspace.
struct Replay {
    code: Option<i32>,
    /// Each case record as `<crate> <name> <outcome>`, sorted.
    cases: Vec<String>,
    /// The code of each diagnostic of subrosa, sorted.
    codes: Vec<String>,
    /// The message, the notes, and the help of each diagnostic of subrosa, in order, by its code.
    texts: Vec<(String, String)>,
    /// The crate of each action and run unit of the build, sorted.
    built: Vec<String>,
    /// For each case record that holds a status, `<crate> <name> <status> <stderr digest>`, sorted.
    alone: Vec<String>,
    /// For each test record, `<crate> <status> <runs> <new> <seed>` of its counters, then `stderr` when it names a blob
    /// of its standard error, then the kind of each found input, sorted.
    #[cfg_attr(
        windows,
        expect(dead_code, reason = "only the tests of campaigns read it, which need ASan")
    )]
    counters: Vec<String>,
    /// The `path` of each found input of each test record, in order.
    #[cfg_attr(
        windows,
        expect(dead_code, reason = "only the tests of campaigns read it, which need ASan")
    )]
    found: Vec<String>,
}

impl Replay {
    fn run(scratch: &Scratch, args: &[&str]) -> Self {
        Self::with(scratch, args, &[])
    }

    /// [`Replay::run`] with the variables `vars` too.
    fn with(scratch: &Scratch, args: &[&str], vars: &[(&str, &str)]) -> Self {
        let runs = scratch.0.parent().unwrap().join("runs");
        for entry in fs::read_dir(scratch.0.parent().unwrap()).unwrap().flatten() {
            if entry.file_name().to_string_lossy().starts_with("runs.") {
                match entry.path().is_dir() {
                    true => fs::remove_dir_all(entry.path()).unwrap(),
                    false => fs::remove_file(entry.path()).unwrap(),
                }
            }
        }
        let output = bounded(
            scratch
                .command(&[&["--format", "json"], args].concat())
                .env("RUNS", &runs)
                .envs(vars.iter().copied()),
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let parsed = |kind: &str| -> Vec<Json> { records(&stdout, kind).into_iter().map(Json::parse).collect() };
        let ours: Vec<Json> = (parsed("diagnostic").into_iter())
            .filter(|record| !record.get("severity").text().is_empty())
            .collect();
        let mut codes: Vec<String> = ours.iter().map(|record| record.get("code").text().to_owned()).collect();
        codes.sort();
        let texts = (ours.iter())
            .map(|record| {
                let text = [
                    record.get("message").text(),
                    &record.get("notes").texts().join("; "),
                    &record.get("help").texts().join("; "),
                ];
                (record.get("code").text().to_owned(), text.join(" | "))
            })
            .collect();
        let cases = parsed("case");
        let line = |record: &Json, keys: &[&str]| -> String {
            keys.iter()
                .map(|key| record.get(key).text())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut lines: Vec<String> = cases
            .iter()
            .map(|record| line(record, &["crate", "name", "outcome"]))
            .collect();
        lines.sort();
        let mut alone: Vec<String> = (cases.iter())
            .filter(|record| record.get("status") != &Json::Null)
            .map(|record| line(record, &["crate", "name", "status", "stderr"]))
            .collect();
        alone.sort();
        let mut built: Vec<String> = (parsed("actions").first().iter())
            .flat_map(|actions| actions.get("crates").texts().into_iter().map(str::to_owned))
            .collect();
        built.sort();
        let count = |value: &Json| match value {
            Json::Number(count) => count.to_string(),
            _ => "null".to_owned(),
        };
        let tests = parsed("test");
        let mut counters: Vec<String> = (tests.iter())
            .map(|record| {
                let counted = ["runs", "new", "seed"].map(|key| count(record.get("counters").get(key)));
                let kept = (record.get("stderr") != &Json::Null).then_some(" stderr");
                let found = (record.get("found").items().iter()).map(|found| format!(" {}", found.get("kind").text()));
                format!(
                    "{} {}{}{}",
                    line(record, &["crate", "status"]),
                    counted.join(" "),
                    kept.unwrap_or_default(),
                    found.collect::<String>()
                )
            })
            .collect();
        counters.sort();
        let found = (tests.iter())
            .flat_map(|record| record.get("found").items())
            .map(|found| found.get("path").text().to_owned())
            .collect();
        Self {
            code: output.status.code(),
            cases: lines,
            codes,
            texts,
            built,
            alone,
            counters,
            found,
        }
    }
}

/// The lines that each process of the fuzz crate `krate` appended to the file of `RUNS` in the last [`Replay`].
fn processes(scratch: &Scratch, krate: &str) -> String {
    fs::read_to_string(scratch.0.parent().unwrap().join(format!("runs.{krate}"))).unwrap_or_default()
}

pub(super) fn owned(lines: &[&str]) -> Vec<String> {
    lines.iter().map(|line| (*line).to_owned()).collect()
}

/// Contract: a fuzz crate stays out of a default `sr test`, as the
/// workspace of cargo-fuzz stays out of `cargo test`. `sr test kind:fuzz` replays each input of `corpus/<crate>/` as a
/// case, in the mode of libFuzzer for files. After an input fails, a new process takes each input after it. Each input
/// that fails keeps the output of its process, and SR5077 names it. A process that fails with no failed input gives one
/// SR5077. `[test] timeout` reaches libFuzzer as `-timeout`, and an input that runs
/// past it fails with SR5024. A process that does not end after its last input fails with SR5024 at the deadline of its
/// batch, and each input keeps its outcome. A retry runs each input that failed, and `--fail-fast` stops after the last
/// attempt. One process takes the inputs whose paths fill 32,000 bytes. With `--no-capture`, the input that ends each
/// process keeps its output. Each argument after `--` goes to each process. A fuzz crate with no input replays an empty
/// file, as a campaign of libFuzzer starts, and SR5063 says so. So the check `fuzz` of `sr ci` holds for a project with no
/// tracked corpus. Catches a fuzz crate in a default run, a lost resume after a crash, a lost output of a crash or a
/// timeout, a timeout of a batch in place of an input, a passed input that SR5024 names when its process does not end,
/// a lost retry, a command line past the limit of Windows, a silent skip of an empty corpus, and a check that passes a
/// target that cannot start. Oracle: the lines of libFuzzer, which the fixture prints, and the inputs, by hand. Each path
/// of 133 bytes takes 136 of the 32,000, so a process takes 235 of them.
#[test]
fn a_fuzz_crate_replays_each_input_of_its_corpus() {
    let corpus = [
        ("a-seed", "hello"),
        ("b-crash", "crash"),
        ("c-seed", "world"),
        ("d-crash", "crash"),
    ];
    let scratch = fuzzed("fuzz-replay", &["parse", "empty"], &corpus);
    let replay = Replay::run(&scratch, &["test"]);
    assert_eq!(
        (replay.code, replay.cases, replay.codes, processes(&scratch, "parse")),
        (Some(0), owned(&["util greets passed"]), Vec::new(), String::new())
    );
    // The nodes of the crates of the fixture: the compiles of the library of `util` and of the test harnesses of `util`
    // and `app`, then the runs of both harnesses and of the doctests of `util`.
    let built: Vec<&str> = (replay.built.iter().map(String::as_str))
        .filter(|krate| ["util", "app", "parse", "empty"].contains(krate))
        .collect();
    assert_eq!(built, ["app", "app", "util", "util", "util", "util"]);
    // `b-crash` fails in the middle of the first process, and `d-crash` at the end of the second. Each keeps the
    // output of its own process.
    let replay = Replay::run(&scratch, &["test", "kind:fuzz"]);
    let replayed = owned(&[
        "empty empty input passed",
        "parse a-seed passed",
        "parse b-crash failed",
        "parse c-seed passed",
        "parse d-crash failed",
    ]);
    let codes = owned(&["SR5017", "SR5063", "SR5077", "SR5077"]);
    assert_eq!(
        (
            replay.code,
            replay.cases,
            replay.codes.clone(),
            processes(&scratch, "parse")
        ),
        (Some(1), replayed, codes.clone(), "4\n2\n".to_owned())
    );
    // The replay runs each fuzz binary from `deps/`, so it places no final file.
    let finals: Vec<String> = (fs::read_dir(scratch.0.join("target/debug")).unwrap().flatten())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("parse") || name.starts_with("empty"))
        .collect();
    assert_eq!(finals, Vec::<String>::new());
    let crashed = if cfg!(windows) { "exit -1073740791" } else { "exit 77" };
    let alone: Vec<(&str, &str)> = (replay.alone.iter())
        .map(|line| {
            let (case, digest) = line.rsplit_once(' ').unwrap();
            (case, digest)
        })
        .collect();
    let (b, d) = (format!("parse b-crash {crashed}"), format!("parse d-crash {crashed}"));
    assert_eq!(
        alone.iter().map(|(case, _)| *case).collect::<Vec<_>>(),
        [b.as_str(), d.as_str()]
    );
    assert!(
        alone.iter().all(|(_, digest)| digest.starts_with("b3:")) && alone[0].1 != alone[1].1,
        "{alone:?}"
    );
    let empty = "the fuzz crate `empty` of `app` has no input in `corpus/empty/`, so `sr test` replays only the empty \
                 input |  | commit an input to the corpus";
    assert_eq!(
        (replay.texts.iter())
            .find(|(code, _)| code == "SR5063")
            .map(|(_, text)| text.as_str()),
        Some(empty)
    );
    let replay = Replay::run(&scratch, &["test", "kind:fuzz", "--failed"]);
    let failed = owned(&[
        "empty empty input filtered",
        "parse a-seed filtered",
        "parse b-crash failed",
        "parse c-seed filtered",
        "parse d-crash failed",
    ]);
    assert_eq!(
        (replay.code, replay.cases, replay.codes, processes(&scratch, "parse")),
        (Some(1), failed, codes, "2\n1\n".to_owned())
    );
    let replay = Replay::run(&scratch, &["test", "kind:fuzz", "!crate:empty", "--fail-fast"]);
    let halted = owned(&[
        "parse a-seed passed",
        "parse b-crash failed",
        "parse c-seed unstarted",
        "parse d-crash unstarted",
    ]);
    assert_eq!(
        (replay.code, replay.cases, replay.codes, processes(&scratch, "parse")),
        (Some(1), halted, owned(&["SR5017", "SR5077"]), "4\n".to_owned())
    );
    // With a retry, `--fail-fast` stops only after the last attempt: the second attempt stops at `b-crash`.
    let pin = pinned::channel();
    let root =
        |more: &str| format!("[workspace]\nmembers = [\"util\", \"app\"]\n\n[toolchain]\nchannel = \"{pin}\"\n{more}");
    scratch.write("subrosa.toml", &root("\n[test]\nretries = 1\n"));
    let replay = Replay::run(&scratch, &["test", "kind:fuzz", "crate:parse", "--fail-fast"]);
    let retried = owned(&[
        "parse a-seed passed",
        "parse b-crash failed",
        "parse c-seed passed",
        "parse d-crash failed",
    ]);
    assert_eq!(
        (replay.code, replay.cases, replay.codes, processes(&scratch, "parse")),
        (
            Some(1),
            retried,
            owned(&["SR5017", "SR5077", "SR5077"]),
            "4\n2\n2\n".to_owned()
        )
    );
    // A retry runs `b-flaky` alone, and it passes.
    fs::remove_file(scratch.0.join("app/corpus/parse/b-crash")).unwrap();
    fs::remove_file(scratch.0.join("app/corpus/parse/d-crash")).unwrap();
    scratch.write("app/corpus/parse/b-flaky", "flaky");
    let replay = Replay::run(&scratch, &["test", "kind:fuzz", "crate:parse"]);
    let flaky = owned(&["parse a-seed passed", "parse b-flaky passed", "parse c-seed passed"]);
    assert_eq!(
        (replay.code, replay.cases, replay.codes, processes(&scratch, "parse")),
        (Some(0), flaky, owned(&["SR5026"]), "3\n1\n1\n".to_owned())
    );
    // libFuzzer stops `c-hang` at the timeout of one input, after `b-crash` failed in the process before.
    fs::remove_file(scratch.0.join("app/corpus/parse/b-flaky")).unwrap();
    scratch.write("app/corpus/parse/b-crash", "crash");
    scratch.write("app/corpus/parse/c-hang", "hang");
    scratch.write("app/corpus/parse/d-seed", "seed");
    fs::remove_file(scratch.0.join("app/corpus/parse/c-seed")).unwrap();
    scratch.write("subrosa.toml", &root("\n[test]\ntimeout = 3\n"));
    let replay = Replay::run(&scratch, &["test", "kind:fuzz", "crate:parse"]);
    let timed = owned(&[
        "parse a-seed passed",
        "parse b-crash failed",
        "parse c-hang failed",
        "parse d-seed passed",
    ]);
    assert_eq!(
        (replay.code, replay.cases, replay.codes, processes(&scratch, "parse")),
        (
            Some(1),
            timed,
            owned(&["SR5017", "SR5024", "SR5077", "SR5077"]),
            "4 -timeout=3\n2 -timeout=3\n1 -timeout=3\n".to_owned()
        )
    );
    let stopped = "a run of `c-hang` of the fuzz crate `parse` of `app` took longer than its timeout of 3 s | \
                   libFuzzer stopped the process, and the input failed | raise `timeout` in the `[test]` table of the \
                   root `subrosa.toml`, or make the test end sooner";
    assert_eq!(
        (replay.texts.iter())
            .find(|(code, _)| code == "SR5024")
            .map(|(_, text)| text.as_str()),
        Some(stopped)
    );
    // A process that does not end after the `Executed` line of its last input runs to the deadline of its batch. Each
    // input keeps its outcome, and SR5024 names the fuzz crate, not `e-linger`.
    for name in ["b-crash", "c-hang"] {
        fs::remove_file(scratch.0.join("app/corpus/parse").join(name)).unwrap();
    }
    scratch.write("app/corpus/parse/e-linger", "linger");
    scratch.write("subrosa.toml", &root("\n[test]\ntimeout = 1\n"));
    let replay = Replay::run(&scratch, &["test", "kind:fuzz", "crate:parse"]);
    let lingered = owned(&["parse a-seed passed", "parse d-seed passed", "parse e-linger passed"]);
    assert_eq!(
        (replay.code, replay.cases, replay.codes, processes(&scratch, "parse")),
        (
            Some(1),
            lingered,
            owned(&["SR5017", "SR5024", "SR5077"]),
            "3 -timeout=1\n".to_owned()
        )
    );
    let whole = "a run of the fuzz crate `parse` of `app` took longer than its timeout of 1 s | subrosa stopped the \
                 process, which did not end after its last input | raise `timeout` in the `[test]` table of the root \
                 `subrosa.toml`, or make the test end sooner";
    assert_eq!(
        (replay.texts.iter())
            .find(|(code, _)| code == "SR5024")
            .map(|(_, text)| text.as_str()),
        Some(whole)
    );
    // One process takes 235 paths of 136 bytes, and the second the other 67. With `--no-capture`, the last input of
    // each process keeps its output.
    scratch.write("subrosa.toml", &root(""));
    for name in ["d-seed", "e-linger"] {
        fs::remove_file(scratch.0.join("app/corpus/parse").join(name)).unwrap();
    }
    scratch.write("app/corpus/parse/c-seed", "world");
    let mut long: Vec<String> = (0..300).map(|at| format!("{at:0>120}")).collect();
    for name in &long {
        scratch.write(&format!("app/corpus/parse/{name}"), "seed");
    }
    long.extend(["a-seed".to_owned(), "c-seed".to_owned()]);
    let mut passed: Vec<String> = long.iter().map(|name| format!("parse {name} passed")).collect();
    passed.sort();
    let args = [
        "test",
        "kind:fuzz",
        "crate:parse",
        "--no-capture",
        "--",
        "-rss_limit_mb=2048",
    ];
    let replay = Replay::run(&scratch, &args);
    assert_eq!(
        (replay.code, replay.cases, replay.codes, processes(&scratch, "parse")),
        (
            Some(0),
            passed,
            Vec::new(),
            "235 -rss_limit_mb=2048\n67 -rss_limit_mb=2048\n".to_owned()
        )
    );
    let ended: Vec<&str> = (replay.alone.iter())
        .map(|line| line.rsplit_once(' ').unwrap().0)
        .collect();
    let first = format!("parse {:0>120} exit 0", 234);
    assert_eq!(ended, [first.as_str(), "parse c-seed exit 0"]);
    // A plan of `sr ci` gives `fuzz` an item for each fuzz crate, and one shard covers each item.
    scratch.write("subrosa.toml", &root("\n[policy]\nrequired = [\"test\", \"fuzz\"]\n"));
    scratch.write(".gitignore", "/store/\n/target/\n");
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    let ([planned, shard, whole], code) = partitioned(&scratch, &[]);
    assert_eq!(code, Some(0));
    let mut items: Vec<String> = assignments(&planned).into_iter().map(|(_, _, work)| work).collect();
    items.sort();
    let tests = [
        "fuzz empty fuzz",
        "fuzz parse fuzz",
        "test app bin test",
        "test util lib",
        "test util lib test",
    ];
    assert_eq!(items, tests);
    let ends: Vec<String> = item_ends(&shard).into_iter().map(|(_, status)| status).collect();
    assert_eq!(ends, ["ran"; 5]);
    assert_eq!(obligations(&whole), ["test passed", "fuzz passed"]);
    // With no corpus, each crate replays the empty input, and `sr ci` and its plan hold `fuzz`.
    fs::remove_dir_all(scratch.0.join("app/corpus")).unwrap();
    let (code, whole) = scratch.sr_in("whole", &["ci", "--format", "json"]);
    let (_, planned) = scratch.sr_in("plans", &["ci", "--plan", "--format", "json"]);
    assert_eq!(
        (code, obligations(&whole), obligations(&planned)),
        (
            Some(0),
            owned(&["test passed", "fuzz passed"]),
            owned(&["test planned", "fuzz planned"])
        )
    );
    // A target that fails on an empty file fails its replay.
    scratch.write(
        "app/fuzz/empty.rs",
        "fn main() {\n    let input = std::env::args().nth(1).unwrap();\n    assert!(!std::fs::read(input).unwrap().is_empty());\n}\n",
    );
    let replay = Replay::run(&scratch, &["test", "kind:fuzz"]);
    assert_eq!(
        (replay.code, replay.cases, replay.codes),
        (
            Some(1),
            owned(&["empty empty input failed", "parse empty input passed"]),
            owned(&["SR5017", "SR5063", "SR5063", "SR5077"])
        )
    );
}

/// Contract: libFuzzer runs the inputs of a process in the order of its arguments, so each
/// input before the last `Running` line passed. A line of libFuzzer can follow the output of a target on one line. The
/// input of the last `Running` line failed when the process failed with no `Executed` line for it, and a new process
/// takes each input after it. A line that names no input of the process is output of the target. A second line for one
/// input makes the lines unknown, and an exit before the first input gives no line: then each input of the process
/// takes its status. A last line with no end is the text that it holds. Catches a passed input that a glued line
/// fails, a failure of the inputs after a crash that no process runs again, and the line of a target that hides the
/// lines of libFuzzer. On Linux, a file name that is no UTF-8 gives SR5064, where its lossy name failed its batch with
/// no cause. Oracle: the order of the file mode of libFuzzer (`FuzzerDriver.cpp` of libfuzzer-sys 0.4.13,
/// `RunIndividualFiles`), and the inputs, by hand.
#[test]
fn the_replay_reads_the_lines_of_libfuzzer() {
    let scratch = fuzzed(
        "fuzz-lines",
        &["glued", "twice", "early", "cut"],
        &[
            ("a-seed", "seed"),
            ("b-glue", "glue"),
            ("c-unknown", "unknown"),
            ("d-crash", "crash"),
            ("e-seed", "seed"),
        ],
    );
    let corpus = |krate: &str, inputs: &[(&str, &str)]| {
        for (input, bytes) in inputs {
            scratch.write(&format!("app/corpus/{krate}/{input}"), bytes);
        }
    };
    corpus(
        "twice",
        &[("a-seed", "seed"), ("b-twice", "twice"), ("c-crash", "crash")],
    );
    corpus("early", &[("a-early", "early"), ("b-seed", "seed")]);
    corpus("cut", &[("a-seed", "seed"), ("b-cut", "cut"), ("c-seed", "seed")]);
    let replay = Replay::run(&scratch, &["test", "kind:fuzz"]);
    let cases = owned(&[
        "cut a-seed passed",
        "cut b-cut failed",
        "cut c-seed passed",
        "early a-early failed",
        "early b-seed failed",
        "glued a-seed passed",
        "glued b-glue passed",
        "glued c-unknown passed",
        "glued d-crash failed",
        "glued e-seed passed",
        "twice a-seed failed",
        "twice b-twice failed",
        "twice c-crash failed",
    ]);
    assert_eq!((replay.code, replay.cases), (Some(1), cases));
    let runs = ["glued", "twice", "early", "cut"].map(|krate| processes(&scratch, krate));
    assert_eq!(runs, ["5\n1\n", "3\n", "2\n", "3\n1\n"]);
    // APFS of macOS and NTFS keep a name that is no UTF-8 out, so the case is one of Linux.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let mut manifest = fs::read_to_string(scratch.0.join("app/subrosa.toml")).unwrap();
        manifest.push_str("\n[crates.named]\nkind = \"fuzz\"\npath = \"fuzz/named.rs\"\n");
        scratch.write("app/subrosa.toml", &manifest);
        scratch.write("app/fuzz/named.rs", LIBFUZZER);
        scratch.write("app/corpus/named/a-seed", "seed");
        let name = std::ffi::OsStr::from_bytes(b"b-\xff");
        fs::write(scratch.0.join("app/corpus/named").join(name), "seed").unwrap();
        let replay = Replay::run(&scratch, &["test", "kind:fuzz", "crate:named"]);
        let refused = "the corpus of the fuzz crate `named` of `app` holds a file whose name is no UTF-8: `b-\u{fffd}` |  | \
                       rename the file: the name of a case is UTF-8, as libFuzzer names each input that it finds";
        let texts: Vec<&str> = (replay.texts.iter())
            .filter(|(code, _)| code == "SR5064")
            .map(|(_, text)| text.as_str())
            .collect();
        assert_eq!(
            (replay.code, replay.cases, texts, processes(&scratch, "named")),
            (Some(1), Vec::new(), vec![refused], String::new())
        );
    }
}

/// Contract: `sr fuzz --runs <n>` builds each fuzz crate in the profile `fuzz` with
/// ASan, and runs a campaign of each one at once, each on one token, in its package: `<binary> <scratch> <corpus>
/// -artifact_prefix=<found>/ -print_final_stats=1 -runs=<n> -seed=<s> -reload=0`. The scratch corpus of `--runs` is a
/// new directory of the operation, so the same command runs the same inputs, with the seed 1 when none is given.
/// `--seconds` reads and writes `target/fuzz/corpus/<package>/<crate>/`, and gives a seed only when `--seed` does. A
/// corpus directory with an entry of any kind is read, and a crate with none takes no corpus. The `test` record counts
/// the runs, the new inputs, and the seed. It names a blob of the output of a campaign that failed, and none of one
/// that passed. Its `found` gives the file of the blob of each found input, which SR5062 names too. A campaign that
/// crashes fails with SR5062, which names the kind and the blob
/// of its input, with the bytes of the input, its seed, the first `SUMMARY:` line of its output, and the command `sr fuzz
/// <crate> -p <package> <options> --input <blob>`, with each option that changes the binary, such as `--profile` and
/// `--features`. That command runs the input alone in the mode for files, fails with SR5062, and gives the blob a new
/// age. A campaign that found only slow units names no command, and beside a timeout the command names the timeout. One
/// input that passes prints its output, also from a relative path. An input of the corpus gets no help to copy it
/// there. One crate name in two root packages needs `-p`. With `--no-capture`, a campaign that passed prints its kept
/// output: its head, a line for the bytes left out, and its tail, and a target that prints 2 MiB keeps its counters.
/// `--fail-fast` starts no campaign after a failure. Each fuzz binary has the final file
/// `target/<profile>/<crate>`, also of a custom profile that inherits `fuzz`. The profile gives the sanitizer after the
/// seven flags of cargo-fuzz, and the stack depth after it on Linux, and the walk holds `cfg(fuzzing)` there and not in
/// `sr test`. A crate that is no fuzz crate is SR4003, so is a request with no fuzz crate, and a named crate that
/// `requires` leaves out is SR4006, also beside a campaign that runs. A profile that does not inherit `fuzz` is SR4026,
/// also one that a lock domain names.
/// No budget, two budgets, and a value that libFuzzer reads as another value are usage errors, and so are `--input`
/// with a directory, with two crates, and with a budget. A blob that a campaign finds again takes a new age. Catches a
/// scratch corpus that is not empty under `--runs`, a `--runs` that removes the scratch corpus of `--seconds`, a
/// missing seed, a reload under `--runs`, another order of the arguments, a corpus argument for a crate with no corpus,
/// campaigns in series, also with `RUST_TEST_THREADS=1`, a found input that is lost or that a sweep can take at once, a
/// record that names no file of a found input, or another file than SR5062, a help to copy an input that does not exist, a command of SR5062 that does not run its input or builds another binary,
/// a command of a slow unit, a relative input that the process does not find in its package, a lost output of one
/// input, a blob of the output of a campaign that passed, which nothing prints, a capture of a campaign with no bound,
/// a wrong count of the bytes left out, a directory as an input, which
/// libFuzzer fuzzes with no limit, a missing final file, a dependency under `cfg(fuzzing)` that does not link, and a `sr
/// fuzz` that fuzzes nothing or leaves out a named crate and passes. Oracle: the command above and the lines of
/// the probe of libFuzzer, which the fixture prints, by hand.
/// The campaigns of `lex` and `parse` run at one time, which needs two CPU slots. Its own machine keeps both slots
/// available.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn own_machine_a_campaign_gets_a_reproducible_command() {
    let crates = ["parse", "lex", "boom", "bang", "bare", "slow"];
    let scratch = fuzzed("fuzz-campaign", &crates, &[("a-seed", "hello")]);
    // `lex` holds one directory, and `bare` has no corpus. `boom` and `bang` crash, and `slow` finds a slow unit.
    // `gated` needs a feature. `util` takes `leaf` under `cfg(fuzzing)`.
    scratch.write("app/corpus/lex/nested/input", "deep");
    scratch.write("app/corpus/slow/a-slow", "slow one");
    scratch.write("app/corpus/boom/a-crash", "crash boom");
    scratch.write("app/corpus/bang/a-crash", "crash bang");
    let mut manifest = fs::read_to_string(scratch.0.join("app/subrosa.toml")).unwrap();
    manifest.push_str("\n[features]\nextra = []\n\n[crates.gated]\nkind = \"fuzz\"\npath = \"fuzz/gated.rs\"\n");
    manifest.push_str("requires = [\"extra\"]\n");
    scratch.write("app/subrosa.toml", &manifest);
    scratch.write("app/fuzz/gated.rs", LIBFUZZER);
    let mut root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    root.push_str("\n[profile.deep]\ninherits = \"fuzz\"\n");
    scratch.write("subrosa.toml", &root);
    let util = "[package]\nname = \"util\"\n\n[cfg]\nfuzzing = []\n\n\
                [deps]\nleaf = { path = \"../leaf\", when = \"cfg(fuzzing)\" }\n";
    scratch.write("util/subrosa.toml", util);
    let lib = "pub fn greet() -> &'static str {\n    \"hi\"\n}\n\n#[cfg(fuzzing)]\npub fn extra() -> u8 {\n    \
               leaf::one()\n}\n\n#[test]\nfn greets() {}\n";
    scratch.write("util/src/lib.rs", lib);
    let leaf = "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    scratch.write("leaf/Cargo.toml", leaf);
    scratch.write("leaf/src/lib.rs", "pub fn one() -> u8 {\n    1\n}\n");
    let real = fs::canonicalize(&scratch.0).unwrap();
    // Each argument of the last campaign of `krate`, then `|` and each file of the scratch corpus at its start. The
    // scratch corpus of `--seconds` shows as `<scratch>`, and the directories of the operation as `<runs>` and
    // `<found>/`.
    let command = |krate: &str| -> String {
        let scratched = real.join("target/fuzz/corpus/app").join(krate).display().to_string();
        let stored = |path: &str, below: &str| {
            path.ends_with(&format!("/{below}/app/{krate}"))
                && [&scratch.0, &real]
                    .iter()
                    .any(|root| Path::new(path).starts_with(root.join("store")))
        };
        let line = processes(&scratch, krate).lines().last().unwrap_or_default().to_owned();
        (line.split(' '))
            .map(|arg| match arg.strip_prefix("-artifact_prefix=") {
                _ if arg == scratched => "<scratch>".to_owned(),
                _ if stored(arg, "scratch") => "<runs>".to_owned(),
                Some(prefix) if stored(prefix.trim_end_matches('/'), "found") => "-artifact_prefix=<found>/".to_owned(),
                _ => arg.to_owned(),
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    // `sr build` places each fuzz binary, as `cargo fuzz build` does, and links `leaf`. The sanitizer comes after the
    // flags of cargo-fuzz, and the stack depth after it on Linux.
    let build = ["build", "--kind", "fuzz", "--profile", "fuzz", "--sanitize", "address"];
    let built = Replay::run(&scratch, &build);
    assert_eq!((built.code, built.built.contains(&"leaf".to_owned())), (Some(0), true));
    let planned = String::from_utf8(scratch.sr(&[&build[..], &["--plan"]].concat()).stdout).unwrap();
    let flags = "-Cllvm-args=-simplifycfg-branch-fold-threshold=0 -Zsanitizer=address";
    let deep = format!("{flags} -Cllvm-args=-sanitizer-coverage-stack-depth");
    assert!(
        planned.contains(flags) && planned.contains(&deep) == cfg!(target_os = "linux"),
        "{planned}"
    );
    let placed = ["parse", "lex"].map(|krate| scratch.0.join("target/fuzz").join(krate).is_file());
    assert_eq!(placed, [true, true]);
    // Two campaigns at once on two tokens, as `RUST_TEST_THREADS` bounds no campaign. `sr fuzz` places the binary too.
    fs::remove_file(scratch.0.join("target/fuzz/parse")).unwrap();
    let vars = [("TOGETHER", "2"), ("RUST_TEST_THREADS", "1")];
    let campaign = Replay::with(
        &scratch,
        &["fuzz", "parse", "lex", "--runs", "50", "--jobs", "2"],
        &vars,
    );
    assert_eq!(
        (
            campaign.code,
            campaign.cases,
            campaign.counters,
            command("parse"),
            command("lex"),
            scratch.0.join("target/fuzz/parse").is_file()
        ),
        (
            Some(0),
            owned(&["lex lex passed", "parse parse passed"]),
            owned(&["lex exit 0 50 1 1", "parse exit 0 50 1 1"]),
            "<runs> corpus/parse -artifact_prefix=<found>/ -print_final_stats=1 -runs=50 -seed=1 -reload=0 | "
                .to_owned(),
            "<runs> corpus/lex -artifact_prefix=<found>/ -print_final_stats=1 -runs=50 -seed=1 -reload=0 | ".to_owned(),
            true
        )
    );
    // `--seconds` keeps its scratch corpus, and `--runs` leaves it, so the second `--seconds` finds the first input.
    let timed = Replay::run(&scratch, &["fuzz", "parse", "--seconds", "1"]);
    let timed = (timed.counters, command("parse"));
    let seeded = Replay::run(&scratch, &["fuzz", "parse", "--runs", "50", "--seed", "7"]);
    let seeded = (seeded.counters, command("parse"));
    let again = Replay::run(&scratch, &["fuzz", "parse", "--seconds", "1", "--seed", "5"]);
    assert_eq!(
        (timed, seeded, (again.counters, command("parse"))),
        (
            (
                owned(&["parse exit 0 1000 1 3596577115"]),
                "<scratch> corpus/parse -artifact_prefix=<found>/ -print_final_stats=1 -max_total_time=1 | ".to_owned(),
            ),
            (
                owned(&["parse exit 0 50 1 7"]),
                "<runs> corpus/parse -artifact_prefix=<found>/ -print_final_stats=1 -runs=50 -seed=7 -reload=0 | "
                    .to_owned(),
            ),
            (
                owned(&["parse exit 0 1000 1 5"]),
                "<scratch> corpus/parse -artifact_prefix=<found>/ -print_final_stats=1 -max_total_time=1 -seed=5 | new-1"
                    .to_owned(),
            ),
        )
    );
    // A crash fails the campaign with SR5062, which names the blob of the input, with its bytes. The `path` of the input
    // in `found` of the `test` record names the same blob, so a program copies the input from the record.
    let crashed = Replay::run(&scratch, &["fuzz", "boom", "--runs", "5"]);
    let recorded: Vec<Option<String>> = (crashed.found.iter())
        .map(|path| fs::read_to_string(path).ok())
        .collect();
    let text = |replay: &Replay, code: &str| -> String {
        let texts = replay.texts.iter().filter(|(held, _)| held == code);
        texts.map(|(_, text)| text.clone()).collect()
    };
    let refused = text(&crashed, "SR5062");
    let found = |text: &str, kind: &str| -> String {
        let after = text.split(&format!("{kind} input `")).nth(1);
        after
            .and_then(|rest| rest.split('`').next())
            .unwrap_or_default()
            .to_owned()
    };
    let blob = found(&refused, "crash");
    let expected = format!(
        "the campaign of the fuzz crate `boom` of `app` failed: it exited with code 77 | its output gives `SUMMARY: \
         libFuzzer: deadly signal`; it found the crash input `{blob}`; the path in the output of libFuzzer names no file \
         now: the blob is the input; its seed is 1 | run the input alone with `sr fuzz boom -p app --input {blob}`; fix \
         the cause, then copy each input into `corpus/boom/` of the package as a regression"
    );
    assert_eq!(
        (
            crashed.code,
            crashed.cases,
            crashed.counters,
            crashed.codes,
            refused,
            crashed.found,
            recorded
        ),
        (
            Some(1),
            owned(&["boom boom failed"]),
            owned(&["boom exit 77 5 1 1 stderr crash"]),
            owned(&["SR5017", "SR5062"]),
            expected,
            vec![blob.clone()],
            vec![Some("crash boom".to_owned())]
        )
    );
    // A campaign that finds the bytes of a blob again gives that blob a new age, so no sweep removes the input that
    // SR5062 names.
    let day = std::time::Duration::from_secs(86_400);
    fs::File::open(&blob)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + day)
        .unwrap();
    assert_eq!(Replay::run(&scratch, &["fuzz", "boom", "--runs", "5"]).code, Some(1));
    let aged = fs::metadata(&blob).unwrap().modified().unwrap().elapsed().unwrap();
    assert!(aged < day, "{aged:?}");
    // The command of that help runs the input alone, in the mode for files with no flag, and fails with SR5062 too. Its
    // blob takes a new age. An input that passes prints its output, also from a path that is relative to the working
    // directory of `sr`, which is not the directory of the package. An input of the corpus gets no help to copy it there.
    fs::File::open(&blob)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + day)
        .unwrap();
    let alone = Replay::run(&scratch, &["fuzz", "boom", "-p", "app", "--input", &blob]);
    let aged = fs::metadata(&blob).unwrap().modified().unwrap().elapsed().unwrap();
    let failure = format!(
        "the input `{blob}` of the fuzz crate `boom` of `app` failed: it exited with code 77 |  | fix the cause, then \
         copy the input into `corpus/boom/` of the package as a regression"
    );
    let refused = text(&alone, "SR5062");
    assert_eq!(
        (
            alone.code,
            alone.cases,
            alone.codes,
            refused,
            processes(&scratch, "boom"),
            aged < day
        ),
        (
            Some(1),
            owned(&["boom boom failed"]),
            owned(&["SR5017", "SR5062"]),
            failure,
            "1\n".to_owned(),
            true
        )
    );
    let committed = Replay::run(&scratch, &["fuzz", "boom", "--input", "app/corpus/boom/a-crash"]);
    let path = real.join("app/corpus/boom/a-crash").display().to_string();
    let failure = format!("the input `{path}` of the fuzz crate `boom` of `app` failed: it exited with code 77 |  | ");
    assert_eq!((committed.code, text(&committed, "SR5062")), (Some(1), failure));
    // With `--profile` and `--features`, the command names both, so it builds the binary that found the input, and it
    // fails the same way.
    let options = ["--profile", "deep", "--features", "extra"];
    let featured = Replay::run(&scratch, &[&["fuzz", "boom", "--runs", "5"][..], &options].concat());
    let help = text(&featured, "SR5062");
    let printed = (help.split('`').find(|part| part.starts_with("sr fuzz "))).unwrap_or_default();
    let again: Vec<&str> = printed.split(' ').skip(1).collect();
    let rerun = Replay::run(&scratch, &again);
    assert_eq!(
        (printed, rerun.code, rerun.codes),
        (
            format!("sr fuzz boom -p app --profile deep --features extra --input {blob}").as_str(),
            Some(1),
            owned(&["SR5017", "SR5062"])
        )
    );
    // A slow unit passes alone, so a failed campaign that found only slow units names no command. Beside a timeout, the
    // command names the timeout.
    let slow = Replay::with(&scratch, &["fuzz", "slow", "--runs", "5"], &[("FAIL", "slow")]);
    let refused = text(&slow, "SR5062");
    scratch.write("app/corpus/slow/b-timeout", "timeout slow");
    let late = Replay::run(&scratch, &["fuzz", "slow", "--runs", "5"]);
    let timed = text(&late, "SR5062");
    let timeout = found(&timed, "timeout");
    assert_eq!(
        (
            slow.counters,
            refused.contains("--input"),
            late.counters,
            timed.contains(&format!("--input {timeout}`"))
        ),
        (
            owned(&["slow exit 1 null null 1 stderr slow-unit"]),
            false,
            owned(&["slow exit 70 5 1 1 stderr slow-unit timeout"]),
            true
        )
    );
    // `--no-capture` prints the kept output of a campaign that passed: its head, a line for the bytes left out, and
    // its tail. A target that prints 2 MiB keeps its counters, and its campaign passes.
    let chatty = bounded(
        scratch
            .command(&["fuzz", "parse", "--runs", "5", "--no-capture"])
            .env("CHATTY", "parse"),
    );
    let stderr = String::from_utf8(chatty.stderr).unwrap();
    let kept = [
        "Output of the fuzz crate `parse` of `app` (exit 0):\n",
        "\n[subrosa left out 1769472 bytes of this output]\nxxx",
        "Fuzzed the fuzz crate `parse` of `app`: 5 runs, 1 new input, seed 1\n",
    ];
    assert_eq!(
        (chatty.status.code(), kept.map(|text| stderr.contains(text))),
        (Some(0), [true; 3])
    );
    let input = scratch.sr(&["fuzz", "parse", "--input", "app/corpus/parse/a-seed"]);
    let path = real.join("app/corpus/parse/a-seed").display().to_string();
    let output =
        format!("Output of the fuzz crate `parse` of `app` (exit 0):\nRunning: {path}\nExecuted {path} in 0 ms\n");
    let stderr = String::from_utf8(input.stderr).unwrap();
    assert_eq!(
        (
            input.status.code(),
            stderr.contains(&output),
            stderr.contains("· 1 input passed")
        ),
        (Some(0), true, true),
        "{stderr}"
    );
    // A campaign that fails with no input says so. A crate with no corpus directory takes no corpus.
    let failed = Replay::with(&scratch, &["fuzz", "bare", "--runs", "5"], &[("FAIL", "bare")]);
    let failure = "the campaign of the fuzz crate `bare` of `app` failed: it exited with code 1 | it found no input; \
                   its seed is 1 | ";
    let refused = text(&failed, "SR5062");
    assert_eq!(
        (failed.code, failed.counters, refused, command("bare")),
        (
            Some(1),
            owned(&["bare exit 1 null null 1 stderr"]),
            failure.to_owned(),
            "<runs> -artifact_prefix=<found>/ -print_final_stats=1 -runs=5 -seed=1 -reload=0 | ".to_owned()
        )
    );
    // With `--fail-fast` and one token, the campaign after the first failure does not start. This shows no read of the
    // failure after the grant: that needs another taker of the token between the list and the grant.
    let fast = Replay::run(
        &scratch,
        &["fuzz", "boom", "bang", "--runs", "5", "--fail-fast", "--jobs", "1"],
    );
    let mut outcomes: Vec<&str> = fast.cases.iter().map(|case| case.rsplit(' ').next().unwrap()).collect();
    outcomes.sort_unstable();
    assert_eq!((fast.code, outcomes), (Some(1), vec!["failed", "unstarted"]));
    // A custom profile that inherits `fuzz` runs, and so do two equal names.
    let deep = Replay::run(&scratch, &["fuzz", "parse", "--profile", "deep", "--runs", "5"]);
    let twice = Replay::run(&scratch, &["fuzz", "parse", "parse", "--runs", "5"]);
    assert_eq!(
        (
            deep.code,
            deep.cases,
            scratch.0.join("target/deep/parse").is_file(),
            twice.code
        ),
        (Some(0), owned(&["parse parse passed"]), true, Some(0))
    );
    // `sr test` links no `leaf`: no `cfg(fuzzing)` holds there.
    let tested = Replay::run(&scratch, &["test"]);
    assert_eq!(
        (tested.code, tested.built.contains(&"leaf".to_owned())),
        (Some(0), false)
    );
    let refusals = [
        (&["fuzz", "nothing", "--runs", "1"][..], Some(1), &["SR4003"][..]),
        (&["fuzz", "-p", "util", "--runs", "1"][..], Some(1), &["SR4003"][..]),
        (
            &["fuzz", "gated", "--runs", "1"][..],
            Some(1),
            &["SR4006", "SR5033"][..],
        ),
        (
            &["fuzz", "parse", "gated", "--runs", "1"][..],
            Some(1),
            &["SR4006", "SR5033"][..],
        ),
        (
            &["fuzz", "--profile", "release", "--runs", "1"][..],
            Some(1),
            &["SR4026"][..],
        ),
        (&["fuzz"][..], Some(2), &["SR0006"][..]),
        (&["fuzz", "--runs", "1", "--seconds", "1"][..], Some(2), &["SR0004"][..]),
        (&["fuzz", "--seconds", "0"][..], Some(2), &["SR0004"][..]),
        (&["fuzz", "--seconds", "2147483648"][..], Some(2), &["SR0004"][..]),
        (&["fuzz", "--runs", "2147483648"][..], Some(2), &["SR0004"][..]),
        (&["fuzz", "--runs", "1", "--seed", "0"][..], Some(2), &["SR0004"][..]),
        (
            &["fuzz", "--runs", "1", "--seed", "4294967296"][..],
            Some(2),
            &["SR0004"][..],
        ),
        (
            &["fuzz", "parse", "--input", "app/corpus/parse"][..],
            Some(2),
            &["SR0004"][..],
        ),
        (
            &["fuzz", "parse", "lex", "--input", "app/corpus/parse/a-seed"][..],
            Some(2),
            &["SR0004"][..],
        ),
        (
            &["fuzz", "parse", "--input", "app/corpus/parse/a-seed", "--runs", "1"][..],
            Some(2),
            &["SR0004"][..],
        ),
    ];
    for (args, code, refused) in refusals {
        let replay = Replay::run(&scratch, args);
        assert_eq!((replay.code, replay.codes), (code, owned(refused)), "{args:?}");
    }
    // The profile of a lock domain replaces `fuzz` too.
    let domain = format!("{root}\n[domains.own]\nmembers = [\"app\"]\nprofile = \"release\"\n");
    scratch.write("subrosa.toml", &domain);
    let own = Replay::run(&scratch, &["fuzz", "parse", "--runs", "1"]);
    assert_eq!((own.code, own.codes), (Some(1), owned(&["SR4026"])));
    scratch.write("subrosa.toml", &root);
    // A crate name of two root packages: `--input` needs `-p`.
    let mut util = fs::read_to_string(scratch.0.join("util/subrosa.toml")).unwrap();
    util.push_str("\n[crates.parse]\nkind = \"fuzz\"\npath = \"fuzz/parse.rs\"\n");
    scratch.write("util/subrosa.toml", &util);
    scratch.write("util/fuzz/parse.rs", LIBFUZZER);
    let input = ["fuzz", "parse", "--input", "app/corpus/parse/a-seed"];
    let twice = Replay::run(&scratch, &input);
    let named = Replay::run(&scratch, &[&input[..], &["-p", "app"]].concat());
    assert_eq!(
        (twice.code, twice.codes, named.code, named.cases),
        (Some(1), owned(&["SR0004"]), Some(0), owned(&["parse parse passed"]))
    );
}

/// Contract: `sr fuzz --minimize` reads the committed corpus of each fuzz crate as libFuzzer
/// lists it, then runs `<binary> -merge=1 -artifact_prefix=<found>/ <out> <corpus> <scratch>` in each package, with the
/// committed corpus and the scratch corpus of `--seconds` when each is there. Then it writes all corpora in one edit set
/// with its journal. A committed input that the merge keeps keeps its file and its name, also in a subdirectory, and
/// the first in path order of equal bytes stays. Each other file that it read goes, and a file that came later stays. A
/// scratch input that the merge keeps joins the corpus under the name that the merge gave it, also in a corpus
/// directory that did not exist, and over a file of that name that goes. A second minimization changes nothing. A
/// failed merge, a merge that an input fails, a budget, a journal or a corpus that cannot be written, a file that does
/// not read, a kept file of the name of other kept bytes, a named crate that `requires` leaves out (SR4006), and on
/// Linux a name that is no UTF-8 each change no corpus.
/// Catches a renamed regression input, a file that stays, a lost scratch input, a set for each crate, a set with no
/// journal, a write after a failed merge or its line, a lost input that fails a merge, a `test` record of a merge with no
/// `found`, a removed late file, a lost corpus directory, a second copy of an input of a subdirectory, and two edits of
/// one file. Oracle: the merge of the fixture keeps the shortest input of each first byte, writes no output, and writes
/// an input that starts with `!` as a crash, by hand.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn minimize_keeps_the_names_of_kept_inputs() {
    use std::os::unix::fs::PermissionsExt as _;

    let scratch = fuzzed(
        "fuzz-minimize",
        &["parse", "lex"],
        &[("a-seed", "seed"), ("b-same", "seed")],
    );
    scratch.write("app/corpus/parse/c-long", "seedling");
    scratch.write("app/corpus/parse/d-x", "x");
    // A file of the name that the merge gives `new`, a subdirectory, and a directory that libFuzzer does not enter.
    scratch.write("app/corpus/parse/6e6577", "nnnn");
    scratch.write("app/corpus/parse/old/f-deep", "f");
    scratch.write("app/corpus/parse/old/g-same", "seed");
    scratch.write("app/corpus/parse/.cache/h", "hidden");
    scratch.write("target/fuzz/corpus/app/parse/new-1", "new");
    scratch.write("target/fuzz/corpus/app/parse/new-2", "xx");
    scratch.write("target/fuzz/corpus/app/lex/new-1", "lex");
    // Each file below the corpus of `krate` with its bytes, in path order.
    let corpus = |krate: &str| -> Vec<String> {
        let dir = scratch.0.join("app/corpus").join(krate);
        let (mut files, mut dirs) = (Vec::new(), vec![dir.clone()]);
        while let Some(at) = dirs.pop() {
            for path in (fs::read_dir(&at).into_iter().flatten()).map(|entry| entry.unwrap().path()) {
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                let name = path.strip_prefix(&dir).unwrap().to_string_lossy().into_owned();
                files.push(format!("{name} {}", String::from_utf8_lossy(&fs::read(&path).unwrap())));
            }
        }
        files.sort();
        files
    };
    let before = (corpus("parse"), corpus("lex"));
    let text = |replay: &Replay| -> String {
        (replay.texts.iter())
            .map(|(code, text)| format!("{code} {text}\n"))
            .collect()
    };
    // A failed merge, a merge that an input fails, a budget, a journal that cannot be written, a corpus that cannot be
    // written, a kept file of the name of other kept bytes, a file that does not read, a named crate that `requires`
    // leaves out, and a name that is no UTF-8 leave each corpus as it was. Either corpus is the one that cannot be written, so a set for each crate writes the other
    // one. A failed run prints no line of a corpus.
    let failed = bounded(scratch.command(&["fuzz", "--minimize"]).env("FAIL", "lex"));
    let failed = (failed.status.code(), String::from_utf8(failed.stderr).unwrap());
    scratch.write("app/corpus/parse/e-bang", "!bang");
    let crashed = Replay::run(&scratch, &["fuzz", "--minimize"]);
    fs::remove_file(scratch.0.join("app/corpus/parse/e-bang")).unwrap();
    let budget = Replay::run(&scratch, &["fuzz", "--minimize", "--runs", "5"]);
    let state = (fs::read_dir(scratch.0.join("store/state")).unwrap())
        .map(|entry| entry.unwrap().path())
        .find(|path| path.is_dir())
        .unwrap();
    let held = |dir: &Path| -> Replay {
        fs::create_dir_all(dir).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
        let replay = Replay::run(&scratch, &["fuzz", "--minimize"]);
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        replay
    };
    let unjournaled = text(&held(&state.join("edits-v1")));
    let unwritten = [
        text(&held(&scratch.0.join("app/corpus/parse"))),
        text(&held(&scratch.0.join("app/corpus/lex"))),
    ];
    scratch.write("app/corpus/parse/79", "q");
    scratch.write("target/fuzz/corpus/app/parse/y-1", "y");
    let named = Replay::run(&scratch, &["fuzz", "--minimize"]);
    fs::remove_file(scratch.0.join("app/corpus/parse/79")).unwrap();
    fs::remove_file(scratch.0.join("target/fuzz/corpus/app/parse/y-1")).unwrap();
    let locked = scratch.0.join("app/corpus/parse/d-x");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let unread = Replay::run(&scratch, &["fuzz", "--minimize"]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
    // A crate that the command names and `requires` leaves out fails the command with SR4006.
    let manifest = fs::read_to_string(scratch.0.join("app/subrosa.toml")).unwrap();
    let gated = "\n[features]\nextra = []\n\n[crates.gated]\nkind = \"fuzz\"\npath = \"fuzz/gated.rs\"\n\
                 requires = [\"extra\"]\n";
    scratch.write("app/subrosa.toml", &format!("{manifest}{gated}"));
    scratch.write("app/fuzz/gated.rs", LIBFUZZER);
    let unplanned = Replay::run(&scratch, &["fuzz", "parse", "gated", "--minimize"]);
    scratch.write("app/subrosa.toml", &manifest);
    fs::remove_file(scratch.0.join("app/fuzz/gated.rs")).unwrap();
    let real = fs::canonicalize(&scratch.0).unwrap();
    let blob = (text(&crashed).split("crash input `").nth(1))
        .and_then(|rest| rest.split('`').next())
        .unwrap_or_default()
        .to_owned();
    let crash = format!(
        "SR5062 the minimization of the fuzz crate `parse` of `app` failed: an input failed | it found the crash input \
         `{blob}`; the path in the output of libFuzzer names no file now: the blob is the input; no corpus changes | run \
         the input alone with `sr fuzz parse -p app --input {blob}`\n"
    );
    let renamed = "/app/corpus/parse/79`: the merge keeps it, and also other bytes of its name |  | rename the file, \
                   then run the command again: libFuzzer names an input by the SHA-1 of its bytes\n";
    assert_eq!(
        (
            (failed.0, failed.1.contains("Minimized")),
            (
                crashed.code,
                &crashed.codes,
                &crashed.counters,
                fs::read_to_string(&blob).ok()
            ),
            (budget.code, &budget.codes),
            (named.code, text(&named).contains(renamed)),
            (unread.code, &unread.codes),
            (unplanned.code, &unplanned.codes),
        ),
        (
            (Some(1), false),
            (
                Some(1),
                &owned(&["SR5017", "SR5062"]),
                &owned(&["lex exit 0 null null null", "parse exit 0 null null null crash"]),
                Some("!bang".to_owned())
            ),
            (Some(2), &owned(&["SR0004"])),
            (Some(1), true),
            (Some(1), &owned(&["SR0012", "SR5017"])),
            (Some(1), &owned(&["SR4006", "SR5033"])),
        )
    );
    assert!(
        failed.1.contains(
            "error[SR5062]: the minimization of the fuzz crate `lex` of `app` failed: it exited with code 1\n"
        ),
        "{}",
        failed.1
    );
    assert!(text(&crashed).contains(&crash), "{}", text(&crashed));
    assert!(
        unjournaled.contains("SR5045 cannot write the journal of the corpus file `"),
        "{unjournaled}"
    );
    assert!(
        unwritten
            .iter()
            .all(|text| text.contains("SR5045 cannot write the corpus file `")),
        "{unwritten:?}"
    );
    assert!(
        text(&named).contains("SR5045 cannot write the corpus file `"),
        "{}",
        text(&named)
    );
    assert!(
        text(&unread).contains("SR0012 cannot read `")
            && text(&unread).contains("/app/corpus/parse/d-x`: Permission denied"),
        "{}",
        text(&unread)
    );
    // APFS of macOS keeps a name that is no UTF-8 out, so the case is one of Linux.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let unnamed = scratch
            .0
            .join("app/corpus/parse")
            .join(std::ffi::OsStr::from_bytes(b"b-\xff"));
        fs::write(&unnamed, "seed").unwrap();
        let refused = Replay::run(&scratch, &["fuzz", "--minimize"]);
        fs::remove_file(&unnamed).unwrap();
        let expected = "SR5064 the corpus of the fuzz crate `parse` of `app` holds a file whose name is no UTF-8: \
                        `b-\u{fffd}` |  | rename the file: the name of a case is UTF-8, as libFuzzer names each input \
                        that it finds\n";
        assert_eq!(
            (refused.code, text(&refused).contains(expected)),
            (Some(1), true),
            "{}",
            text(&refused)
        );
    }
    assert_eq!((corpus("parse"), corpus("lex")), before);
    // The merge of `parse` keeps `seed` of `a-seed`, `x` of `d-x`, `f` of `old/f-deep`, and `new` of the scratch
    // corpus, which replaces `nnnn` of `6e6577`. It does not read `late`, which comes after its list, or `.cache/h`.
    // That of `lex` keeps `lex` of its scratch corpus, in a corpus directory that does not exist. A second
    // minimization changes nothing.
    fs::remove_dir(scratch.0.join("app/corpus/lex")).unwrap();
    let runs = scratch.0.parent().unwrap().join("runs");
    let minimized = bounded(
        scratch
            .command(&["fuzz", "--minimize"])
            .env("RUNS", &runs)
            .env("LATE", "parse"),
    );
    let args = processes(&scratch, "parse")
        .lines()
        .last()
        .unwrap_or_default()
        .to_owned();
    let merged = (args.split(' '))
        .map(|arg| match arg.strip_prefix("-artifact_prefix=") {
            Some(prefix) if prefix.ends_with("/found/app/parse/") => "-artifact_prefix=<found>/".to_owned(),
            _ if arg.ends_with("/merged/app/parse") => "<out>".to_owned(),
            _ if arg == real.join("target/fuzz/corpus/app/parse").display().to_string() => "<scratch>".to_owned(),
            _ => arg.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" ");
    let stderr = String::from_utf8(minimized.stderr).unwrap();
    let lines = [
        "Minimized the corpus of the fuzz crate `parse` of `app`: 4 inputs, 4 files removed, 1 file added\n",
        "Minimized the corpus of the fuzz crate `lex` of `app`: 1 input, 0 files removed, 1 file added\n",
    ];
    let kept = (corpus("parse"), corpus("lex"));
    let again = Replay::run(&scratch, &["fuzz", "--minimize"]);
    assert_eq!(
        (
            minimized.status.code(),
            lines.map(|line| stderr.contains(line)),
            merged,
            again.code
        ),
        (
            Some(0),
            [true; 2],
            "-merge=1 -artifact_prefix=<found>/ <out> corpus/parse <scratch>".to_owned(),
            Some(0)
        )
    );
    let expected = (
        owned(&[
            ".cache/h hidden",
            "6e6577 new",
            "a-seed seed",
            "d-x x",
            "late late",
            "old/f-deep f",
        ]),
        owned(&["6c6578 lex"]),
    );
    assert_eq!((kept, (corpus("parse"), corpus("lex"))), (expected.clone(), expected));
}

/// The workspace of the tests of test groups, of the thread bound, and of the grant of a run. Its root
/// holds the `[test]` `table`. Its member `util` has the test crates `a` and `b`, and each one holds the cases
/// `grouped_one` and `grouped_two`, then `more`. A grouped case marks itself for 500 ms, and fails when it sees the mark
/// of another grouped case. So it fails when two grouped cases run at once. `marks(name)` is the directory `name` of
/// marks in the package. The binaries build first.
pub(super) fn grouped_cases(name: &str, table: &str, more: &str) -> Scratch {
    let scratch = Scratch::new(name);
    scratch.write("subrosa.toml", &grouped_root(table));
    let mut manifest =
        "[package]\nname = \"util\"\n\n[crates.util]\nkind = \"lib\"\ntest = false\ndoctest = false\n".to_owned();
    let cases = format!(
        "fn marks(name: &str) -> std::path::PathBuf {{\n    \
         let dir = std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(name);\n    \
         std::fs::create_dir_all(&dir).unwrap();\n    dir\n}}\n\n\
         fn grouped(name: &str) {{\n    let marks = marks(\"grouped\");\n    \
         let mark = marks.join(format!(\"{{}}-{{name}}\", env!(\"CARGO_CRATE_NAME\")));\n    \
         std::fs::write(&mark, \"\").unwrap();\n    \
         let end = std::time::Instant::now() + std::time::Duration::from_millis(500);\n    \
         while std::time::Instant::now() < end {{\n        \
         assert_eq!(std::fs::read_dir(&marks).unwrap().count(), 1, \"another grouped case runs\");\n        \
         std::thread::sleep(std::time::Duration::from_millis(10));\n    }}\n    \
         std::fs::remove_file(&mark).unwrap();\n}}\n\n\
         #[test]\nfn grouped_one() {{\n    grouped(\"one\");\n}}\n\n\
         #[test]\nfn grouped_two() {{\n    grouped(\"two\");\n}}\n{more}"
    );
    for name in ["a", "b"] {
        writeln!(
            manifest,
            "\n[crates.{name}]\nkind = \"test\"\npath = \"cases/{name}.rs\""
        )
        .unwrap();
        scratch.write(&format!("util/cases/{name}.rs"), &cases);
    }
    scratch.write("util/subrosa.toml", &manifest);
    let built = scratch.sr(&["build", "--kind", "test", "--profile", "test", "--set", "jobs=4"]);
    assert_eq!(built.status.code(), Some(0));
    scratch
}

/// The root `subrosa.toml` of [`grouped_cases`], with the `[test]` `table`.
pub(super) fn grouped_root(table: &str) -> String {
    format!(
        "[workspace]\nmembers = [\"util\"]\n\n[toolchain]\nchannel = \"{}\"\n\n{table}",
        pinned::channel()
    )
}
