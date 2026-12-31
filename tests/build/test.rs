//! `sr test` and `sr bench`: the runs of test binaries, their cases, their groups, and their outcomes.

use super::Scratch;
use super::age;
use super::case_outcomes;
use super::compiled;
use super::exit_of;
use super::git;
use super::grouped_cases;
use super::grouped_root;
use super::json::Json;
use super::manifest;
use super::partitioned;
use super::pending_handoffs;
use super::pinned;
use super::reaped;
use super::records;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;

/// A test group supplies its program only to selected readers. A broken fixture of another group must stay out.
/// Fixture programs use their own feature resolution. The test harness gets both programs only at run time.
/// The ordinary app and its fixture have the same name. Only the ordinary app links the full library.
/// Rebuilding the helper invalidates its reader, but keeps the path stable for a test that only reads the environment.
#[test]
fn test_fixtures_keep_their_linked_inputs() {
    let scratch = Scratch::new("test-fixtures");
    scratch.root(
        &["app", "util"],
        r#"
[test.groups.client]
tests = ["package:app kind:test"]
fixtures = ["HELPER=util/util"]

[test.groups.other]
tests = ["package:app kind:bin"]
fixtures = ["OTHER=util/other"]
"#,
    );
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n[features]\nfull = []\n",
    );
    scratch.write(
        "util/src/lib.rs",
        r#"pub fn greet() -> &'static str { if cfg!(feature = "full") { "full" } else { "default" } }"#,
    );
    scratch.write("util/src/main.rs", "fn main() { println!(\"helper\"); }");
    scratch.write("util/src/bin/other.rs", "compile_error!(\"broken fixture\");");
    scratch.write(
        "app/tests/main.rs",
        r#"#[test]
fn environment() {
    assert!(std::env::vars_os().any(|(key, _)| key == "HELPER"));
}
#[test]
fn programs() {
    assert_eq!(option_env!("APP_FIXTURE"), None);
    assert_eq!(option_env!("HELPER"), None);
    let run = |name| std::process::Command::new(std::env::var_os(name).unwrap()).output().unwrap().stdout;
    assert_eq!(run("APP_FIXTURE"), b"default\n");
    assert_eq!(run("HELPER"), b"helper\n");
    assert_eq!(run("CARGO_BIN_EXE_app"), b"full\n");
}
"#,
    );
    age(&scratch.0);
    let run = || {
        let output = scratch.sr(&[
            "--format",
            "json",
            "test",
            "-p",
            "app",
            "kind:test",
            "--features",
            "util/full",
            "--fixture",
            "APP_FIXTURE=app/app",
        ]);
        let text = String::from_utf8(output.stdout).unwrap();
        let reused = records(&text, "case")
            .into_iter()
            .map(Json::parse)
            .filter(|case| matches!(case.get("reused"), Json::Object(_)))
            .map(|case| case.get("name").text().to_owned())
            .collect::<Vec<_>>();
        (output.status.code(), case_outcomes(&text), reused)
    };
    let cases = |outcome| vec!["app environment passed".to_owned(), format!("app programs {outcome}")];
    assert_eq!(run(), (Some(0), cases("passed"), vec![]));
    scratch.write("util/src/main.rs", "fn main() { println!(\"changed\"); }");
    assert_eq!(run(), (Some(1), cases("failed"), vec!["environment".to_owned()]));
    scratch.write(
        "app/src/main.rs",
        "fn main() {}\n#[test] fn consumer() { panic!(\"started\"); }",
    );
    let blocked = scratch.sr(&["--format", "json", "test", "-p", "app", "kind:bin"]);
    let text = String::from_utf8(blocked.stdout).unwrap();
    assert_eq!(blocked.status.code(), Some(1));
    assert!(text.contains("broken fixture"));
    assert!(case_outcomes(&text).is_empty());
}

/// Contract: a profile with `cfg = ["loom"]` compiles each crate of the target with the cfg, as `RUSTFLAGS="--cfg loom"`
/// does in Cargo. `sr test --profile loom` runs the test file below `cfg(loom)`, with the dependency below that condition.
/// A profile that inherits it keeps the cfg, and so does a lock domain that names it. `sr test` runs neither, and one lock
/// serves both. Without the profile, the variable of the shell stops the run, and the error gives the profile. Catches a
/// loom test that no run of the project starts, a dependency that the lock leaves out, and a cfg that stays for the next
/// run. Oracle: the tests of each file, by hand, and the Cargo reference for `RUSTFLAGS`.
#[test]
fn a_profile_with_a_cfg_runs_the_tests_below_it() {
    let scratch = Scratch::new("profile-cfg");
    let profiles = "\n[profile.loom]\ninherits = \"dev\"\ncfg = [\"loom\"]\n\n[profile.deep]\ninherits = \"loom\"\ncfg = ['depth=\"9\"']\n";
    scratch.root(&["util", "app"], profiles);
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[cfg]\nloom = []\ndepth = [\"9\"]\n\n[test-deps]\nmodel = { path = \"../model\", when = \"cfg(loom)\" }\n\n\
         [crates.loom]\nkind = \"test\"\npath = \"tests/loom.rs\"\n\n[crates.plain]\nkind = \"test\"\npath = \"tests/plain.rs\"\n",
    );
    scratch.write(
        "model/Cargo.toml",
        "[package]\nname = \"model\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    scratch.write("model/src/lib.rs", "pub fn explore() -> bool {\n    cfg!(loom)\n}\n");
    let test = "#![cfg(loom)]\n\n#[test]\nfn explores() {\n    assert!(model::explore());\n}\n\n#[cfg(depth = \"9\")]\n#[test]\nfn explores_deep() {}\n";
    scratch.write("util/tests/loom.rs", test);
    scratch.write("util/tests/plain.rs", "#[test]\nfn plain() {}\n");
    scratch.lock();
    let lock = fs::read_to_string(scratch.0.join("subrosa.lock")).unwrap();
    let below = "{ key = \"test-deps.model\", path = \"model\", when = \"cfg(loom)\" }";
    assert!(lock.contains(below), "{lock}");
    let run = |args: &[&str], flags: Option<&str>| {
        let mut command = scratch.command(&[&["test", "--locked", "--format", "json"], args].concat());
        command.envs(flags.map(|flags| ("RUSTFLAGS", flags)));
        let output = command.output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        (output.status.code(), case_outcomes(&stdout), stdout)
    };
    let passed = |names: &[&str]| names.iter().map(|name| format!("{name} passed")).collect::<Vec<_>>();
    let cases = |args: &[&str]| {
        let (code, cases, stdout) = run(args, None);
        assert_eq!(code, Some(0), "{stdout}");
        cases
    };
    assert_eq!(cases(&[]), passed(&["plain plain"]));
    assert_eq!(cases(&["--profile", "loom"]), passed(&["loom explores", "plain plain"]));
    assert_eq!(
        cases(&["--profile", "deep"]),
        passed(&["loom explores", "loom explores_deep", "plain plain"])
    );
    assert_eq!(cases(&[]), passed(&["plain plain"]));
    let (code, cases, stdout) = run(&[], Some("--cfg loom"));
    let error = r#""code":"SR4037","message":"`RUSTFLAGS` asks for `--cfg loom`, which this run does not take""#;
    let help = "for this run, pass `--profile loom`";
    assert_eq!((code, cases.len()), (Some(1), 0), "{stdout}");
    assert!(stdout.contains(error) && stdout.contains(help), "{stdout}");
    // The run of the profile makes the check, so the variable of an old CI file stays.
    assert_eq!(run(&["--profile", "loom"], Some("--cfg loom")).0, Some(0));
    let domain = format!("{profiles}\n[domains.model]\nmembers = [\"util\"]\nprofile = \"loom\"\n");
    scratch.root(&["util", "app"], &domain);
    scratch.lock();
    let (code, cases, stdout) = run(&[], None);
    assert_eq!(
        (code, cases),
        (Some(0), passed(&["loom explores", "plain plain"])),
        "{stdout}"
    );
}

/// A fixture takes the features of each third-party package from a test of the default members. So that test compiles
/// one variant of each library for its fixtures and its tests. A run of one package reuses the fixture.
/// Catches a second compile of `dep` and of each crate that links it, and a fixture that follows the selection of its
/// run or a member outside the default members. Oracle: the compiles by hand. A test dependency of `app` enables
/// `extra`, and one of `late` enables `more`.
#[test]
fn a_full_test_compiles_one_variant_of_each_library_for_its_fixtures() {
    for policy in ["", "[policy]\nunify-exempt = [\"*\"]\n"] {
        let scratch = Scratch::new("fixture-variants");
        let defaults = "[workspace]\ndefault-members = [\"app\", \"util\", \"other\"]";
        let root = manifest(&["app", "util", "other", "late"], policy);
        scratch.write("subrosa.toml", &root.replace("[workspace]", defaults));
        scratch.write(
            "dep/Cargo.toml",
            "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [features]\nextra = []\nmore = []\n",
        );
        scratch.write("dep/src/lib.rs", "pub const EXTRA: bool = cfg!(feature = \"extra\");\n");
        let package = |name: &str, more: &str| format!("[package]\nname = \"{name}\"\n\n{more}");
        scratch.write(
            "util/subrosa.toml",
            &package("util", "[deps]\ndep = { path = \"../dep\" }\n"),
        );
        scratch.write("util/src/lib.rs", "pub use dep::EXTRA;\n");
        scratch.write("util/src/main.rs", "fn main() {\n    print!(\"{}\", util::EXTRA);\n}\n");
        let dep = |feature: &str| format!("[test-deps]\ndep = {{ path = \"../dep\", features = [\"{feature}\"] }}\n");
        scratch.write(
            "app/subrosa.toml",
            &package("app", &format!("[deps]\nutil = true\n\n{}", dep("extra"))),
        );
        scratch.write("late/subrosa.toml", &package("late", &dep("more")));
        scratch.write("late/src/lib.rs", "");
        scratch.write(
            "app/src/main.rs",
            "fn main() {}\n\n#[test]\nfn program() {\n    let helper = std::env::var_os(\"HELPER\").unwrap();\n    \
             let run = std::process::Command::new(helper).output().unwrap();\n    \
             assert_eq!((run.stdout, util::EXTRA), (b\"true\".to_vec(), true));\n}\n",
        );
        scratch.write("other/subrosa.toml", &package("other", ""));
        scratch.write("other/src/lib.rs", "#[test]\nfn alone() {}\n");
        age(&scratch.0);
        let test = |package: &[&str]| {
            let args = ["test", "--format", "json", "--fixture", "HELPER=util/util"];
            let output = scratch.sr(&[&args, package].concat());
            let text = String::from_utf8(output.stdout).unwrap();
            let Json::Number(compiled) = *Json::parse(records(&text, "build")[0]).get("compiled") else {
                panic!("{text}")
            };
            (output.status.code(), case_outcomes(&text), compiled)
        };
        // `dep`, the libraries of `util` and `other`, the program of `util`, and four harnesses.
        let cases = vec!["app program passed".to_owned(), "other alone passed".to_owned()];
        assert_eq!(test(&[]), (Some(0), cases, 8), "{policy}");
        assert_eq!(
            test(&["-p", "other"]),
            (Some(0), vec!["other alone passed".to_owned()], 0),
            "{policy}"
        );
    }
}

/// A doctest uses the target linker. A raw rustc flag for the same program must leave the doctest runnable.
/// This catches a passing case when the configured linker cannot link its executable.
#[test]
fn doctests_use_the_target_linker_and_keep_raw_rustc_flags_private() {
    let scratch = Scratch::new("doctest-linker");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write(
        "util/src/lib.rs",
        "/// ```\n/// assert_eq!(util::answer(), 42);\n/// ```\npub fn answer() -> u32 { 42 }\n",
    );
    for (setting, exit, outcome) in [
        ("linker = \"tools/missing-doctest-linker\"", 1, "failed"),
        ("rustflags = [\"-Clinker=tools/missing-doctest-linker\"]", 0, "passed"),
    ] {
        scratch.write("subrosa.toml", &format!("{root}\n[target.'cfg(all())']\n{setting}\n"));
        let run = scratch.sr(&["test", "-p", "util", "kind:doctest", "--format", "json"]);
        let stdout = String::from_utf8(run.stdout).unwrap();
        let cases: Vec<_> = records(&stdout, "case").into_iter().map(Json::parse).collect();
        let expected = "util/src/lib.rs - answer (line 1)".replace('/', std::path::MAIN_SEPARATOR_STR);
        assert_eq!(run.status.code(), Some(exit), "{stdout}");
        assert_eq!(
            cases
                .iter()
                .map(|case| (case.get("name").text(), case.get("outcome").text()))
                .collect::<Vec<_>>(),
            [(expected.as_str(), outcome)],
            "{stdout}"
        );
    }
}

/// Contract: on GNU Linux x64, a doctest links with the default linker of rustc, the bundled LLD, as under Cargo. The
/// linker of the system needs five times as long for each example. Catches an option that selects it. Oracle: the name
/// that LLD writes into the ELF comment section, read by GNU readelf.
#[cfg(all(target_arch = "x86_64", target_os = "linux", target_env = "gnu"))]
#[test]
fn a_doctest_uses_the_default_linker() {
    let scratch = Scratch::new("doctest-default-linker");
    let binary = scratch.0.parent().unwrap().join("linked-doctest");
    scratch.write(
        "util/src/lib.rs",
        &format!(
            "/// ```\n/// std::fs::copy(std::env::current_exe().unwrap(), {binary:?}).unwrap();\n/// ```\npub fn example() {{}}\n"
        ),
    );
    let test = scratch.sr(&["test", "-p", "util", "kind:doctest"]);
    assert_eq!(test.status.code(), Some(0), "{}", String::from_utf8_lossy(&test.stderr));
    let dump = Command::new("readelf")
        .args(["-p", ".comment"])
        .arg(binary)
        .output()
        .unwrap();
    assert!(dump.status.success(), "{}", String::from_utf8_lossy(&dump.stderr));
    let comment = String::from_utf8(dump.stdout).unwrap();
    assert!(comment.lines().any(|line| line.contains("Linker: LLD")), "{comment}");
}

/// Test discovery must use the contents of the executable that ran.
/// Large executables of the same length can have different cases despite sharing a link key.
/// The fixture creates different case names in equal-length executables. A size-only key reports cases from the
/// old file.
#[test]
fn the_case_list_identifies_the_executable_bytes() {
    let scratch = Scratch::new("case-list-content");
    let receipt = scratch.0.parent().unwrap().join("executable.txt");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n[crates.util]\nkind = \"lib\"\ntest = false\ndoctest = false\n\
         [crates.probe]\nkind = \"test\"\npath = \"probe.rs\"\n",
    );
    scratch.write(
        "util/probe.rs",
        &format!(
            "static DATA: [u8; 2 << 20] = [7; 2 << 20];\n\
             #[test] fn payload() {{\n\
             assert_eq!(std::hint::black_box(&DATA)[0], 7);\n\
             std::fs::write({receipt:?}, std::env::current_exe().unwrap().to_str().unwrap()).unwrap();\n}}\n"
        ),
    );
    let run = scratch.sr(&["test", "-p", "util"]);
    assert_eq!(run.status.code(), Some(0));
    let file = fs::read_to_string(receipt).unwrap();
    let bytes = fs::read(file).unwrap();
    let expected = format!("{} libtest none", subrosa::digest::B3::of(&bytes));
    let lists: Vec<_> = fs::read_dir(scratch.0.join("store/lists-v1"))
        .unwrap()
        .map(|entry| fs::read(entry.unwrap().path()).unwrap())
        .collect();
    let [list] = lists.as_slice() else {
        panic!("expected one case list")
    };
    assert!(list.starts_with(expected.as_bytes()), "{expected} {list:?}");
}

/// Contract: `sr test` builds the tests and the examples in the `test` profile, as `cargo test` does, and keeps no
/// binary of an example. It runs each test that `cargo test` runs: the unit tests of a library and of a binary, a test
/// crate, a crate with `harness = false`, and the doctests of a library and of a proc macro, named from the root as
/// Cargo names them and run in the directory of the package, with the variables of its package, its `OUT_DIR`, the cfgs
/// of its build script, and its test dependencies. `test = false` and `doctest = false` keep a crate out, as in Cargo.
/// Each case of a libtest binary takes its outcome, also a `should_panic` case and an ignored one. A doctest that
/// rustdoc only compiles takes the name that `cargo test` prints, with ` - compile` or ` - compile fail`. Each run gets
/// the words after `--`, the directory of its package, the variables of the user, the binaries of its package
/// (`CARGO_BIN_EXE_<name>`), and the artifact variables of its compile. It runs from `target/debug/deps/`, beside those
/// binaries, as Cargo runs it. A backtrace of a test names its functions: on Windows, the PDB of each test binary lies
/// beside it, by the name that the binary holds. It runs in the session of subrosa, so a test that opens a terminal and
/// closes it keeps running. It gets the `cargo` of the toolchain as `CARGO`, as `cargo test` gives its own, and no
/// `SUBROSA_CARGO_REPORT`: subrosa answers as `$CARGO` only to build-time code. The output of a failed run prints, then
/// SR5077 shows the line of its panic, `assert_eq!` at line 8, column 5 of the binary, and the command that runs it
/// again, with the words after `--`. A warm `sr test` keys no action and runs each test again, and the event log counts
/// the runs apart from the compiles. Catches a harness that does not run, an outcome read wrong, a doctest named
/// without its mark, a doctest whose `OUT_DIR` is not the directory that its build script wrote, a test that gets no
/// `OUT_DIR` when it runs, lost arguments or variables, a binary that runs from the store, so that
/// `current_exe()/../<name>` names no file, a backtrace with no names because the PDB is not beside the binary
/// (Windows), a run with no `CARGO_BIN_EXE_<name>`, a test that leads its own session, so that SIGHUP ends it when a
/// terminal that it opened closes, a run that gets subrosa as `$CARGO`, so that a test that starts `sr` gets the answer
/// of Cargo, a test skipped because its binary did not change, runs counted as compiles, and a command that drops
/// `--include-ignored`. Oracle: the outcomes and the names that `cargo test` gives this fixture, written by hand.
#[test]
fn sr_test_runs_each_test_that_cargo_test_runs() {
    let scratch = Scratch::new("test");
    let library = "/// ```\n/// assert_eq!(util::greet(), \"hi\");\n/// assert_eq!(env!(\"CARGO_PKG_NAME\"), \"util\");\n\
                   /// assert!(std::path::Path::new(env!(\"OUT_DIR\")).join(\"made\").is_file());\n\
                   /// assert!(std::env::current_dir().unwrap().ends_with(\"util\"));\n\
                   /// assert_eq!(tool::answer(), 42);\n/// ```\n///\n/// ```compile_fail\n/// let x: u32 = \"no\";\n/// ```\n\
                   ///\n/// ```no_run\n/// loop {}\n/// ```\n///\n/// ```ignore\n/// assert!(true);\n/// ```\n\
                   pub fn greet() -> &'static str {\n    \"hi\"\n}\n\n\
                   #[cfg(test)]\nmod tests {\n    #[test]\n    \
                   fn greets() {\n        assert_eq!(super::greet(), \"hi\");\n        \
                   let out = std::env::var_os(\"OUT_DIR\").expect(\"OUT_DIR at run time\");\n        \
                   assert!(std::path::Path::new(&out).join(\"made\").is_file());\n    }\n\n    #[test]\n    \
                   #[ignore = \"slow\"]\n    fn slow() {}\n\n    #[test]\n    #[should_panic]\n    fn panics() {\n        \
                   panic!(\"expected\");\n    }\n}\n\n#[cfg(not(fast))]\ncompile_error!(\"no cfg of the build script\");\n";
    scratch.write("util/src/lib.rs", library);
    let binary = "fn main() {\n    println!(\"{}\", util::greet());\n}\n\n#[test]\nfn fails() {\n    \
                  println!(\"noise from fails\");\n    assert_eq!(1 + 1, 3);\n}\n";
    scratch.write("app/src/main.rs", binary);
    let manifest = "[package]\nname = \"app\"\n\n[deps]\nutil = true\n\n[test-deps]\ntool = { artifact = \"bin\" }\n\n\
                    [crates.custom]\nkind = \"test\"\npath = \"tests/custom.rs\"\nharness = false\n";
    scratch.write("app/subrosa.toml", manifest);
    let root = format!(
        "[workspace]\nmembers = [\"util\", \"app\", \"tool\", \"mac\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    // `cargo test` runs no test of a crate with `test = false`, and no doctest of a library with `doctest = false`.
    let tool = "[package]\nname = \"tool\"\n\n[crates.tool]\nkind = \"lib\"\ntest = false\ndoctest = false\n";
    scratch.write("tool/subrosa.toml", tool);
    scratch.write("tool/src/main.rs", "fn main() {}\n");
    let tool = "/// ```\n/// assert!(false);\n/// ```\npub fn answer() -> u32 {\n    42\n}\n\n\
                #[test]\nfn stays_out() {\n    panic!();\n}\n";
    scratch.write("tool/src/lib.rs", tool);
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[test-deps]\ntool = true\n",
    );
    // rustdoc compiles the library itself, so a doctest needs the cfgs of its build script too. The script writes a
    // file into its `OUT_DIR`, which a doctest finds only in the directory that the script got.
    let script = "fn main() {\n    let out = std::env::var_os(\"OUT_DIR\").unwrap();\n    \
                  std::fs::write(std::path::Path::new(&out).join(\"made\"), \"\").unwrap();\n    \
                  println!(\"cargo::rustc-check-cfg=cfg(fast)\");\n    println!(\"cargo::rustc-cfg=fast\");\n}\n";
    scratch.write("util/build.rs", script);
    scratch.write(
        "mac/subrosa.toml",
        "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
    );
    let mac = "//! ```\n//! assert_eq!(mac::shout!(), \"HI\");\n//! ```\n\n#[proc_macro]\n\
               pub fn shout(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \"\\\"HI\\\"\".parse().unwrap()\n}\n";
    scratch.write("mac/src/lib.rs", mac);
    scratch.write("app/examples/demo.rs", "fn main() {}\n");
    let crate_test = "#[test]\nfn runs_the_binary() {\n    let out = std::process::Command::new(env!(\"CARGO_BIN_EXE_app\"))\
                      .output().unwrap();\n    assert_eq!(String::from_utf8(out.stdout).unwrap(), \"hi\\n\");\n    \
                      assert!(std::env::current_dir().unwrap().ends_with(\"app\"));\n    \
                      assert_eq!(std::env::var(\"FROM_USER\").as_deref(), Ok(\"yes\"));\n    \
                      let tool = std::env::var(\"CARGO_BIN_FILE_TOOL_tool\");\n    \
                      assert_eq!(tool.as_deref(), Ok(env!(\"CARGO_BIN_FILE_TOOL_tool\")));\n    \
                      let cargo = std::path::PathBuf::from(std::env::var_os(\"CARGO\").unwrap());\n    \
                      let named = format!(\"bin/cargo{}\", std::env::consts::EXE_SUFFIX);\n    \
                      assert_eq!((cargo.ends_with(named), std::env::var_os(\"SUBROSA_CARGO_REPORT\")), (true, None));\n    \
                      assert_eq!(std::env::var(\"CARGO_BIN_EXE_app\").as_deref(), Ok(env!(\"CARGO_BIN_EXE_app\")));\n    \
                      let deps = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();\n    \
                      assert!(deps.ends_with(\"target/debug/deps\"), \"{}\", deps.display());\n    \
                      assert!(deps.join(format!(\"../app{}\", std::env::consts::EXE_SUFFIX)).is_file());\n}\n\n\
                      #[test]\nfn symbolized() {\n    \
                      let trace = std::backtrace::Backtrace::force_capture().to_string();\n    \
                      assert!(trace.contains(\"symbolized\"), \"{trace}\");\n}\n";
    // A test that opens a terminal and closes its controller, as the pty tests of nix do. On Unix, a test that leads its
    // session takes that terminal as its own, and SIGHUP ends it.
    let terminal = "\n#[test]\nfn opens_a_terminal() {\n    #[cfg(unix)]\n    {\n        use std::os::fd::AsRawFd;\n        \
                    unsafe extern \"C\" {\n            fn grantpt(fd: i32) -> i32;\n            fn unlockpt(fd: i32) -> i32;\n            \
                    fn ptsname(fd: i32) -> *const std::ffi::c_char;\n        }\n        \
                    let open = |path: &str| std::fs::OpenOptions::new().read(true).write(true).open(path).unwrap();\n        \
                    let controller = open(\"/dev/ptmx\");\n        let fd = controller.as_raw_fd();\n        \
                    assert_eq!(unsafe { (grantpt(fd), unlockpt(fd)) }, (0, 0));\n        \
                    let name = unsafe { std::ffi::CStr::from_ptr(ptsname(fd)) }.to_str().unwrap().to_owned();\n        \
                    let terminal = open(&name);\n        drop(controller);\n        drop(terminal);\n    }\n}\n";
    scratch.write("app/tests/main.rs", &format!("{crate_test}{terminal}"));
    let custom = "use std::io::Write;\n\nfn main() {\n    let args: Vec<String> = std::env::args().skip(1).collect();\n    \
                  let path = std::env::var(\"RUNS\").unwrap();\n    \
                  let mut runs = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();\n    \
                  runs.write_all(format!(\"{}\\n\", args.join(\" \")).as_bytes()).unwrap();\n}\n";
    scratch.write("app/tests/custom.rs", custom);
    // The runs go into `target/`, which is no input, so the second run finds the build warm.
    let runs = scratch.0.join("target").join("runs");
    age(&scratch.0);
    let test = |args: &[&str]| {
        let mut command = scratch.command(args);
        command.env("FROM_USER", "yes").env("RUNS", &runs);
        command.output().unwrap()
    };
    let cold = test(&["test", "--seed", "1", "--", "--include-ignored"]);
    let stderr = String::from_utf8_lossy(&cold.stderr);
    assert_eq!(cold.status.code(), Some(1), "{stderr}");
    assert!(!scratch.0.join("target/debug/examples").exists(), "{stderr}");
    let output = stderr
        .split_once("Output of `fails` of the binary `app` of `app` (exit 101):\n")
        .map(|(_, output)| output);
    assert!(
        output.is_some_and(|output| output.contains("noise from fails\n")),
        "{stderr}"
    );
    let failed = "error[SR5077]: `fails` of the binary `app` of `app` failed: exit 101\n --> app/src/main.rs:8:5\n  |\n\
                  8 |     assert_eq!(1 + 1, 3);\n  |     ^^^^^^^^^^^^^^^^^^^^^ the test panicked here\n  |\n  \
                  = help: run it again with `sr test -p app crate:app kind:bin test:fails --seed 0000000000000001 -- --include-ignored`\n";
    assert!(stderr.contains(failed), "{stderr}");
    assert!(
        stderr
            .lines()
            .any(|line| line.starts_with("test         failed ") && line.ends_with("1 test failed · 12 passed"))
            && !stderr.contains("SR5017"),
        "{stderr}"
    );
    let warm = test(&["--format", "json", "test"]);
    let stdout = String::from_utf8(warm.stdout).unwrap();
    let cases = super::case_fields(&stdout, ["package", "crate", "kind", "name", "outcome"]);
    let build = Json::parse(records(&stdout, "build")[0]);
    assert_eq!(
        (cases, build.get("compiled")),
        (
            [
                "app app bin fails failed",
                "app app test opens_a_terminal passed",
                "app app test runs_the_binary passed",
                "app app test symbolized passed",
                "app custom test custom passed",
                "mac mac proc-macro mac/src/lib.rs - (line 1) passed",
                "util util lib tests::greets passed",
                "util util lib tests::panics passed",
                "util util lib tests::slow ignored",
                "util util lib util/src/lib.rs - greet (line 1) passed",
                "util util lib util/src/lib.rs - greet (line 13) - compile passed",
                "util util lib util/src/lib.rs - greet (line 17) ignored",
                "util util lib util/src/lib.rs - greet (line 9) - compile fail passed",
            ]
            .map(|case| case.replace('/', std::path::MAIN_SEPARATOR_STR))
            .to_vec(),
            &Json::Number(0)
        ),
        "{stdout}"
    );
    assert_eq!(fs::read_to_string(&runs).unwrap(), "--include-ignored\n\n");
    // A warm build ends each action as reused at its start, as the `build` record of its outcome counts it.
    let Json::Number(reused) = build.get("reused") else {
        panic!("invalid build counts: {build:?}")
    };
    let timings = String::from_utf8(scratch.sr(&["query", "timings", "--format", "json"]).stdout).unwrap();
    let timings = Json::parse(timings.lines().next().unwrap());
    let counts = ["compiled", "reused", "test_runs", "test_failures"].map(|key| timings.get(key));
    assert_eq!(
        counts,
        [
            &Json::Number(0),
            &Json::Number(*reused),
            &Json::Number(8),
            &Json::Number(1)
        ],
        "{timings:?}"
    );
}

/// Contract: the doctests of a library and of a proc macro get the `[deps]` and `[test-deps]` of their
/// package, as `cargo test` gives them. This holds also when `test = false` keeps the test harness out of the plan.
/// `test = false` runs no harness, and `doctest = false` runs no doctest. Catches doctests that take their externs from
/// a test harness that the plan does not build: a doctest that uses a `[test-deps]` crate then fails with E0433.
/// Oracle: `cargo test` on the same crates runs the doctests of `mac` and `util`, and each passes. With
/// `doctest = false` on `util`, it runs the doctests of `mac` alone.
#[test]
fn the_doctests_get_the_test_dependencies_also_with_test_false() {
    let scratch = Scratch::new("doctest-deps");
    let root = manifest(&["util", "mac", "probe"], "");
    scratch.write("subrosa.toml", &root);
    let probe = "[package]\nname = \"probe\"\n\n[crates.probe]\nkind = \"lib\"\ntest = false\ndoctest = false\n";
    scratch.write("probe/subrosa.toml", probe);
    scratch.write("probe/src/lib.rs", "pub fn id() -> u8 {\n    1\n}\n");
    let mac =
        "[package]\nname = \"mac\"\n\n[test-deps]\nprobe = true\n\n[crates.mac]\nkind = \"proc-macro\"\ntest = false\n";
    scratch.write("mac/subrosa.toml", mac);
    let mac = "//! ```\n//! assert_eq!(mac::one!(), probe::id());\n//! ```\n\n#[proc_macro]\n\
               pub fn one(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \"1u8\".parse().unwrap()\n}\n";
    scratch.write("mac/src/lib.rs", mac);
    let util = |keys: &str| {
        let manifest = "[package]\nname = \"util\"\n\n[deps]\nmac = true\n\n[test-deps]\nprobe = true\n\n\
                        [crates.util]\nkind = \"lib\"\ntest = false\n";
        scratch.write("util/subrosa.toml", &format!("{manifest}{keys}"));
    };
    util("");
    let lib = "/// ```\n/// assert_eq!(util::one(), mac::one!());\n/// assert_eq!(util::one(), probe::id());\n/// ```\n\
               pub fn one() -> u8 {\n    mac::one!()\n}\n";
    scratch.write("util/src/lib.rs", lib);
    let test = || {
        let output = scratch.sr(&["--format", "json", "test"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let of = |kind: &str, keys: [&str; 2]| {
            let mut records: Vec<String> = (records(&stdout, kind).into_iter().map(Json::parse))
                .map(|record| keys.map(|key| record.get(key).text()).join(" "))
                .collect();
            records.sort();
            records
        };
        (
            output.status.code(),
            of("case", ["name", "outcome"]),
            of("test", ["crate", "harness"]),
        )
    };
    // Cargo names a doctest by the path of its file with the separator of the host.
    let native = |case: &str| case.replace('/', std::path::MAIN_SEPARATOR_STR);
    let mac = native("mac/src/lib.rs - (line 1) passed");
    assert_eq!(
        test(),
        (
            Some(0),
            vec![mac.clone(), native("util/src/lib.rs - one (line 1) passed")],
            vec!["mac doctest".to_owned(), "util doctest".to_owned()]
        )
    );
    util("doctest = false\n");
    assert_eq!(test(), (Some(0), vec![mac], vec!["mac doctest".to_owned()]));
}

/// Contract: a libtest binary runs each case in a process of its
/// own, under a grant that starts with the free tokens. The grant grows when a token comes free and no older request
/// waits, and it never goes above `jobs`. Catches a grant that keeps its first size after an earlier binary gives back
/// its token, and a grant above `jobs`. Oracle: with two jobs, the one case of `a` holds its token for 1 s, and `b`
/// starts with the other. No other request waits when `a` ends. Each of the six cases of `b` marks itself running for
/// 500 ms, then counts the marks of its binary: two after `a` ends, and never more, by hand.
/// The grant of `b` grows to two tokens, which needs two CPU slots. Its own machine keeps both slots available.
#[test]
fn own_machine_a_test_harness_grows_its_grant_when_a_token_comes_free() {
    let scratch = Scratch::new("test-threads");
    scratch.write(
        "subrosa.toml",
        &format!(
            "[workspace]\nmembers = [\"util\"]\n\n[toolchain]\nchannel = \"{}\"\n",
            pinned::channel()
        ),
    );
    let mut manifest =
        "[package]\nname = \"util\"\n\n[crates.util]\nkind = \"lib\"\ntest = false\ndoctest = false\n".to_owned();
    let cases = "use std::io::Write;\n\nfn threads() {\n    \
                 let dir = std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(env!(\"CARGO_CRATE_NAME\"));\n    \
                 std::fs::create_dir_all(&dir).unwrap();\n    let mark = dir.join(std::process::id().to_string());\n    \
                 std::fs::write(&mark, \"\").unwrap();\n    \
                 std::thread::sleep(std::time::Duration::from_millis(500));\n    \
                 let running = std::fs::read_dir(&dir).unwrap().count();\n    std::fs::remove_file(&mark).unwrap();\n    \
                 let seen = dir.with_extension(\"seen\");\n    \
                 let mut seen = std::fs::OpenOptions::new().create(true).append(true).open(seen).unwrap();\n    \
                 seen.write_all(format!(\"{running}\\n\").as_bytes()).unwrap();\n}\n\n\
                 #[test]\nfn one() { threads(); }\n\n#[test]\nfn two() { threads(); }\n\n\
                 #[test]\nfn three() { threads(); }\n\n#[test]\nfn four() { threads(); }\n\n\
                 #[test]\nfn five() { threads(); }\n\n#[test]\nfn six() { threads(); }\n";
    for name in ["a", "b"] {
        writeln!(
            manifest,
            "\n[crates.{name}]\nkind = \"test\"\npath = \"cases/{name}.rs\""
        )
        .unwrap();
        let source = if name == "a" {
            "#[test]\nfn one() {\n    std::thread::sleep(std::time::Duration::from_secs(1));\n}\n"
        } else {
            cases
        };
        scratch.write(&format!("util/cases/{name}.rs"), source);
    }
    scratch.write("util/subrosa.toml", &manifest);
    let built = scratch.sr(&["build", "--kind", "test", "--profile", "test", "--set", "jobs=4"]);
    assert_eq!(built.status.code(), Some(0));
    let ran = scratch
        .command(&["test", "--set", "jobs=2", "--format", "json"])
        .env("RUST_TEST_THREADS", "2")
        .output()
        .unwrap();
    let stdout = String::from_utf8(ran.stdout).unwrap();
    assert_eq!(ran.status.code(), Some(0), "{stdout}");
    let records: Vec<Json> = stdout.lines().map(Json::parse).collect();
    let build = records
        .iter()
        .find(|record| record.get("type").text() == "build")
        .unwrap();
    assert_eq!(build.get("compiled"), &Json::Number(0));
    let mut cases: Vec<String> = records
        .iter()
        .filter(|record| record.get("type").text() == "case")
        .map(|record| ["crate", "name", "outcome"].map(|key| record.get(key).text()).join(" "))
        .collect();
    cases.sort();
    assert_eq!(
        cases,
        [
            "a one passed",
            "b five passed",
            "b four passed",
            "b one passed",
            "b six passed",
            "b three passed",
            "b two passed",
        ],
        "{stdout}"
    );
    // The most cases of `b` that ran at once.
    let seen = fs::read_to_string(scratch.0.join("util/b.seen")).unwrap();
    let most = seen.lines().map(|line| line.parse::<u32>().unwrap()).max();
    assert_eq!(most, Some(2), "{seen}");
}

/// Contract: a case that leaves a process running after it ends keeps its
/// outcome, and the warning SR5039 names it. subrosa kills that process with the tree of the case. A case that waits for
/// its child gets no warning. `--fail-fast` starts no case after the first failed one: each later case of the run is
/// `unstarted`, the `tests` record counts it, and SR5017 says so. Catches a leak that no warning names, a warning for a
/// child that ended, a run that waits for the leaked process, and cases that run, or disappear, after the first failure.
/// Oracle: the fixture, by hand: `leaks` starts the ignored case `sleeps` (30 s) and does not wait, `waits` waits for its
/// own start of `sleeps` with a short argument. Run the one-job fail-fast check first.
/// Without timing history the cases start in list order. A previous run could put a slower passing case first.
#[test]
fn a_leaked_process_warns_and_fail_fast_leaves_later_cases_unstarted() {
    let scratch = Scratch::new("test-leak");
    let root = format!(
        "[workspace]\nmembers = [\"app\"]\n\n[toolchain]\nchannel = \"{}\"\n\n[test]\nreuse = false\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write("app/subrosa.toml", "[package]\nname = \"app\"\n");
    let cases = "fn sleeper(seconds: &str) -> std::process::Child {\n    \
                 std::process::Command::new(std::env::current_exe().unwrap())\n        \
                 .args([\"--exact\", \"sleeps\", \"--include-ignored\"])\n        .env(\"SLEEP\", seconds)\n        \
                 .stdout(std::process::Stdio::null())\n        .spawn()\n        .unwrap()\n}\n\n\
                 #[test]\n#[ignore]\nfn sleeps() {\n    let seconds = std::env::var(\"SLEEP\").unwrap().parse().unwrap();\n    \
                 std::thread::sleep(std::time::Duration::from_secs(seconds));\n}\n\n\
                 #[test]\nfn leaks() {\n    std::mem::forget(sleeper(\"30\"));\n}\n\n\
                 #[test]\nfn waits() {\n    assert!(sleeper(\"0\").wait().unwrap().success());\n}\n";
    scratch.write("app/tests/main.rs", cases);
    let fails =
        "#[test]\nfn a_fails() { panic!(\"first\"); }\n\n#[test]\nfn b_later() {}\n\n#[test]\nfn c_later() {}\n";
    scratch.write("app/src/main.rs", &format!("fn main() {{}}\n\n{fails}"));
    age(&scratch.0);
    // The code, the message, and the notes of each diagnostic, and the crate, the name, and the outcome of each case.
    let run = |args: &[&str]| {
        let begun = std::time::Instant::now();
        let output = scratch.sr(&[&["--format", "json", "--jobs", "1", "test"], args].concat());
        let stdout = String::from_utf8(output.stdout).unwrap();
        let of = |kind: &str, keys: &[&str]| -> Vec<String> {
            let mut records: Vec<String> = (records(&stdout, kind).into_iter().map(Json::parse))
                .map(|record| {
                    (keys.iter())
                        .map(|key| record.get(key).text())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect();
            records.sort();
            records
        };
        let notes: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .map(|record| {
                format!(
                    "{} {} · {}",
                    record.get("code").text(),
                    record.get("message").text(),
                    record.get("notes").texts().join(" ")
                )
            })
            .collect();
        let unstarted = (records(&stdout, "tests").into_iter().map(Json::parse))
            .map(|record| record.get("unstarted") == &Json::Number(2))
            .collect::<Vec<_>>();
        (
            output.status.code(),
            notes,
            of("case", &["crate", "name", "outcome"]),
            unstarted,
            begun.elapsed(),
        )
    };
    // The failure stops each compile that has not started, so both binaries exist before the run.
    let built = scratch.sr(&["test", "--no-run", "-p", "app"]);
    assert_eq!(
        built.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let fail_fast = run(&["--fail-fast", "-p", "app", "--", "a_fails", "b_later", "c_later"]);
    let (code, notes, cases, _, elapsed) = run(&[]);
    let leaked = "SR5039 `leaks` of the test `app` of `app` left a process running after it ended · a process of its \
                  tree still ran 100 ms after the test ended, and subrosa killed it";
    let failed = "SR5077 `a_fails` of the binary `app` of `app` failed: exit 101 · ";
    let counted = "SR5017 test failed · 1 of 5 tests failed · ";
    assert_eq!(
        (code, notes, cases),
        (
            Some(1),
            vec![leaked.to_owned(), failed.to_owned(), counted.to_owned()],
            [
                "app a_fails failed",
                "app b_later passed",
                "app c_later passed",
                "app leaks passed",
                "app sleeps ignored",
                "app waits passed"
            ]
            .map(str::to_owned)
            .to_vec()
        )
    );
    assert!(elapsed < std::time::Duration::from_secs(25), "{elapsed:?}");
    let (code, notes, cases, unstarted, _) = fail_fast;
    let counted = "SR5017 test failed · 1 of 1 test failed · 2 tests did not start, because `--fail-fast` stops at the \
                   first failure";
    assert_eq!(
        (code, notes, cases, unstarted),
        (
            Some(1),
            vec![failed.to_owned(), counted.to_owned()],
            [
                "app a_fails failed",
                "app b_later unstarted",
                "app c_later unstarted",
                "app leaks filtered",
                "app sleeps filtered",
                "app waits filtered"
            ]
            .map(str::to_owned)
            .to_vec(),
            vec![true]
        )
    );
}

/// Contract: a process that a case starts outside the job of its tree (`CREATE_BREAKAWAY_FROM_JOB`), as the detached
/// helper of a nested subrosa starts, leaves the tree, as a Unix process with a session of its own does. The case
/// passes, and no SR5039 names the process. Catches a job that refuses the breakaway: the start fails, or a nested
/// subrosa starts its helper in the tree, and the end of the case kills it with SR5039. Oracle: the Windows contract of
/// `JOB_OBJECT_LIMIT_BREAKAWAY_OK`, by hand: the start succeeds, and the process is no member of the job.
#[cfg(windows)]
#[test]
fn a_process_that_leaves_the_job_of_its_case_is_no_leak() {
    let scratch = Scratch::new("test-breakaway");
    let root = format!(
        "[workspace]\nmembers = [\"app\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write("app/subrosa.toml", "[package]\nname = \"app\"\n");
    scratch.write("app/src/main.rs", "fn main() {}\n");
    // As the helper of a nested subrosa, the process takes no handle of the case, so no pipe of the case stays open.
    let cases = r#"use std::{
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Command, Stdio},
};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetHandleInformation(handle: *mut core::ffi::c_void, mask: u32, flags: u32) -> i32;
}

#[test]
#[ignore]
fn sleeps() {
    std::thread::sleep(std::time::Duration::from_secs(3));
}

#[test]
fn detaches() {
    for handle in [std::io::stdout().as_raw_handle(), std::io::stderr().as_raw_handle()] {
        assert_ne!(unsafe { SetHandleInformation(handle, 1, 0) }, 0);
    }
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "test::sleeps", "--include-ignored"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0100_0000)
        .spawn()
        .unwrap();
    std::mem::forget(child);
}
"#;
    scratch.write("app/tests/main.rs", cases);
    let output = scratch.sr(&["--format", "json", "test"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let codes: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
        .map(|record| record.get("code").text().to_owned())
        .collect();
    let mut cases: Vec<String> = (records(&stdout, "case").into_iter().map(Json::parse))
        .map(|case| format!("{} {}", case.get("name").text(), case.get("outcome").text()))
        .collect();
    cases.sort();
    assert_eq!(
        (output.status.code(), codes, cases),
        (
            Some(0),
            Vec::<String>::new(),
            vec!["detaches passed".to_owned(), "sleeps ignored".to_owned()]
        ),
        "{stdout}"
    );
}

/// Contract: each process tree of a Windows run gets a PDB server endpoint of its own (`_MSPDBSRV_ENDPOINT_`). The
/// end of a tree kills the `mspdbsrv.exe` that `cl.exe` started in it, so that end stops no compile of another tree.
/// Catches trees that share the default endpoint: a compile of one tree then fails with C1090 when another tree ends.
/// Oracle: two cases of one run are two trees, so each case reads a value, and the two values differ.
#[cfg(windows)]
#[test]
fn each_tree_gets_a_pdb_server_endpoint_of_its_own() {
    let scratch = Scratch::new("test-pdb-endpoint");
    let root = format!(
        "[workspace]\nmembers = [\"app\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write("app/subrosa.toml", "[package]\nname = \"app\"\n");
    scratch.write("app/src/main.rs", "fn main() {}\n");
    let seen = scratch.0.join("seen");
    fs::create_dir_all(&seen).unwrap();
    let case = |name: &str| {
        format!(
            "#[test]\nfn {name}() {{\n    let endpoint = std::env::var(\"_MSPDBSRV_ENDPOINT_\").unwrap_or_default();\n    \
             std::fs::write(std::path::Path::new(SEEN).join(\"{name}\"), endpoint).unwrap();\n}}\n"
        )
    };
    scratch.write(
        "app/tests/main.rs",
        &format!("const SEEN: &str = {seen:?};\n\n{}\n{}", case("a"), case("b")),
    );
    let output = scratch.sr(&["test"]);
    let read = |name: &str| fs::read_to_string(seen.join(name)).unwrap_or_default();
    let (a, b) = (read("a"), read("b"));
    assert_eq!(
        (output.status.code(), a.is_empty(), a == b),
        (Some(0), false, false),
        "{a} {b}"
    );
}

/// Contract: a shared test body holds its threads as local tokens, not as machine CPU slots.
/// So a case can run subrosa without the reservation of its body, as a test with a clean environment does. Catches a body
/// that holds each machine slot while its case waits for one: the case never ends. Oracle: the harness has one case
/// for each CPU, so its body takes each thread. One case runs `sr check` of a second workspace, which takes a machine
/// slot. A hang ends at the `timeout` of 120 s, and that case fails.
#[test]
fn a_case_runs_sr_while_its_body_holds_each_thread() {
    let scratch = Scratch::new("nested-slots");
    let inner = Scratch::new("nested-slots-inner");
    let pin = pinned::channel();
    scratch.root(&["util"], "\n[test]\ntimeout = 120\n");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.util]\nkind = \"lib\"\ntest = false\ndoctest = false\n\n\
         [crates.cases]\nkind = \"test\"\npath = \"cases.rs\"\n",
    );
    let mut args = vec!["--set".to_owned(), format!("store={}", inner.0.join("store").display())];
    for (key, value) in pinned::keys(pin, pinned::sysroot()) {
        args.extend(["--set".to_owned(), format!("{key}={value}")]);
    }
    args.push("check".to_owned());
    let mut cases = format!(
        "#[test]\nfn nested() {{\n    let checked = std::process::Command::new({:?})\n        .args({args:?})\n        \
         .current_dir({:?})\n        .env_remove(\"SUBROSA_JOBSERVER\").env_remove(\"CARGO_MAKEFLAGS\").env_remove(\"MAKEFLAGS\")\n        .output()\n        .unwrap();\n    \
         assert!(checked.status.success(), \"{{}}\", String::from_utf8_lossy(&checked.stderr));\n}}\n",
        crate::support::executable(),
        inner.0.display().to_string(),
    );
    let threads = std::thread::available_parallelism().unwrap().get();
    let mut expected = vec!["cases nested passed".to_owned()];
    for case in 1..threads {
        writeln!(cases, "\n#[test]\nfn spare_{case}() {{}}").unwrap();
        expected.push(format!("cases spare_{case} passed"));
    }
    scratch.write("util/cases.rs", &cases);
    let ran = scratch.sr(&["test", "--format", "json"]);
    let stdout = String::from_utf8(ran.stdout).unwrap();
    let mut outcomes: Vec<String> = (stdout.lines().map(Json::parse))
        .filter(|record| record.get("type").text() == "case")
        .map(|record| ["crate", "name", "outcome"].map(|key| record.get(key).text()).join(" "))
        .collect();
    outcomes.sort();
    expected.sort();
    assert_eq!((ran.status.code(), outcomes), (Some(0), expected), "{stdout}");
}

/// Contract: a nested subrosa takes the counted slot of the action that runs it, also
/// when that action removes `SUBROSA_JOBSERVER`. subrosa finds the scope of the action from the native process tree. Catches a
/// nested request to the machine for capacity that its own caller holds: under the exclusive reservation of a bench, it
/// waits until the bench stops it after 120 s. Oracle: the nested `sr check` passes, so the bench passes.
#[test]
fn own_machine_a_nested_sr_without_its_variable_uses_the_reservation_of_its_caller() {
    let scratch = Scratch::new("nested-bench");
    let inner = Scratch::new("nested-bench-inner");
    let pin = pinned::channel();
    scratch.root(&["util"], "");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.nested]\nkind = \"bench\"\npath = \"nested.rs\"\nharness = false\n",
    );
    let mut args = vec!["--set".to_owned(), format!("store={}", inner.0.join("store").display())];
    for (key, value) in pinned::keys(pin, pinned::sysroot()) {
        args.extend(["--set".to_owned(), format!("{key}={value}")]);
    }
    args.push("check".to_owned());
    // `sr bench` has no timeout, so the bench bounds the nested subrosa.
    let bench = format!(
        "use std::time::{{Duration, Instant}};\n\nfn main() {{\n    let log = std::path::Path::new({:?}).join(\"nested.log\");\n    \
         let mut nested = std::process::Command::new({:?})\n        .args({args:?})\n        .current_dir({:?})\n        \
         .env_remove(\"SUBROSA_JOBSERVER\")\n        .stderr(std::fs::File::create(&log).unwrap())\n        .spawn()\n        \
         .unwrap();\n    let started = Instant::now();\n    while nested.try_wait().unwrap().is_none() {{\n        \
         if started.elapsed() > Duration::from_secs(120) {{\n            nested.kill().unwrap();\n            \
         panic!(\"the nested subrosa waits for its caller: {{}}\", std::fs::read_to_string(&log).unwrap());\n        }}\n        \
         std::thread::sleep(Duration::from_millis(50));\n    }}\n    let checked = nested.wait().unwrap();\n    \
         assert!(checked.success(), \"{{}}\", std::fs::read_to_string(&log).unwrap());\n}}\n",
        inner.0.display().to_string(),
        crate::support::executable(),
        inner.0.display().to_string(),
    );
    scratch.write("util/nested.rs", &bench);
    let ran = scratch.sr(&["bench"]);
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert_eq!(ran.status.code(), Some(0), "{stderr}");
    assert!(stderr.ends_with(" · 1 benchmark passed\n"), "{stderr}");
}

/// Contract: a compile of a unit with no sample reserves the default of the design, also when another unit of its
/// workspace has a sample. Catches an unseen unit that takes the peak of another unit of its workspace, which made a
/// cold build of Bevy run two compiles at a time. Oracle: the default of the design, a peak of 512 MiB plus 25
/// percent. The workspace first compiles a crate of another package. A sample belongs to its unit, whose ID holds no
/// path, so each package has a name of this run alone.
#[test]
fn an_unseen_compile_takes_no_peak_of_another_unit() {
    let scratch = Scratch::new("estimates");
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    // The trace of a build of the workspace `dir` whose package `name` has the source `lib`.
    let build = |dir: &str, name: &str, lib: &str| {
        let root = manifest(&["util"], "");
        scratch.write(&format!("{dir}/subrosa.toml"), &root);
        scratch.write(
            &format!("{dir}/util/subrosa.toml"),
            &format!("[package]\nname = \"{name}\"\n"),
        );
        scratch.write(&format!("{dir}/util/src/lib.rs"), lib);
        let trace = scratch.0.join(format!("{dir}.json"));
        let mut command = scratch.command(&["--trace", trace.to_str().unwrap(), "build"]);
        let built = command.current_dir(scratch.0.join(dir)).output().unwrap();
        assert_eq!(
            built.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        fs::read_to_string(&trace).unwrap()
    };
    build("one", &format!("one{since}"), "pub fn one() {}\n");
    let text = build("one", &format!("two{since}"), "pub fn two() {}\n");
    assert_eq!(compile_estimates(&text), ["671088640"]);
}

/// The machine's memory grant in bytes for each rustc process in `text`, in completion order.
fn compile_estimates(text: &str) -> Vec<&str> {
    let span = format!("\"name\":\"rustc{}\",\"cat\":\"process\"", std::env::consts::EXE_SUFFIX);
    (text.split(&span).skip(1))
        .map(|event| {
            let (args, _) = event.split_once("}}").unwrap();
            args.split("\"memory_estimate\":")
                .nth(1)
                .unwrap_or_default()
                .split(',')
                .next()
                .unwrap()
        })
        .collect()
}

/// Contract: a compile that reuses its incremental state is a unit of work of its own, because rustc needs far less
/// memory to reuse the state than to make it. Catches a compile that reserves the peak of the one that made its state:
/// the two checks of a large crate then ran one after the other in the first save on a host of 8 GB. Oracle: the first
/// compile with the state has no sample, so it reserves the default of the design, a peak of 512 MiB plus 25 percent.
/// The next one reserves its last peak, which is lower for a crate of one function. The package has a name of this run
/// alone, because a unit ID holds no path.
#[test]
fn a_compile_with_its_incremental_state_has_an_estimate_of_its_own() {
    let scratch = Scratch::new("incremental-estimate");
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    scratch.root(&["util"], "");
    scratch.write("util/subrosa.toml", &format!("[package]\nname = \"warm{since}\"\n"));
    let estimates = ["one", "two", "three"].map(|name| {
        scratch.write("util/src/lib.rs", &format!("pub fn {name}() {{}}\n"));
        let trace = scratch.0.join(format!("{name}.json"));
        let built = scratch.sr(&["--trace", trace.to_str().unwrap(), "build"]);
        assert_eq!(
            built.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        // The first build also asks the compiler for its version. The compile ends last.
        let text = fs::read_to_string(&trace).unwrap();
        compile_estimates(&text).last().unwrap().parse::<u64>().unwrap()
    });
    assert_eq!(estimates[..2], [640 << 20; 2]);
    assert!(estimates[2] < 640 << 20, "{estimates:?}");
}

/// A check measures metadata work. A first build reserves compiler memory and the library files of each link.
/// Checks and links used to share a history class. An unseen link also ignored its libraries on Linux.
/// The library has no inputs. Its 512 MiB estimate plus 25 percent gives 640 MiB.
/// The binary reads one small archive. Its first grant rounds up to the next 8 MiB, or 648 MiB.
#[test]
fn a_first_link_after_a_check_reserves_its_libraries() {
    // A service keeps its samples across commands, by unit. A unit ID holds no path, so the library takes a name of
    // this run alone, and the binary, which links it, a unit ID of this run alone.
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let name = format!("first{}", since.as_nanos());
    let scratch = Scratch::new("first-link");
    scratch.write("util/subrosa.toml", &format!("[package]\nname = \"{name}\"\n"));
    scratch.write(
        "app/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\n{name} = true\n"),
    );
    scratch.write(
        "app/src/main.rs",
        &format!("fn main() {{\n    println!(\"{{}}\", {name}::greet());\n}}\n"),
    );
    let checked = scratch.sr(&["check"]);
    assert_eq!(checked.status.code(), Some(0));
    let trace = scratch.0.join("build.json");
    let built = scratch.sr(&["--trace", trace.to_str().unwrap(), "build"]);
    assert_eq!(built.status.code(), Some(0));
    let text = fs::read_to_string(&trace).unwrap();
    let mut estimates = compile_estimates(&text);
    estimates.sort_unstable();
    assert_eq!(estimates, ["671088640", "679477248"]);
}

/// Contract: a test binary runs once its link ends, and the link of each binary that its tests
/// run (`CARGO_BIN_EXE_<name>`), beside the rest of the build, with a token of the same pool. It places that binary at
/// its final file itself. Catches run units that wait for the end of the build, also a run unit that waits for the
/// final files of the build, and a final file that is not there when the test runs it. Oracle: the build script of
/// `app` waits until the test of `util` runs the binary `util` and writes its mark, so the build ends only when that
/// test ran first. Without the overlap, the script stops waiting after 20 s and fails the build.
/// The build script of `app` holds one CPU slot, and the test of `util` needs another. Its own machine keeps both
/// slots available.
#[test]
fn own_machine_a_test_binary_runs_once_its_link_ends() {
    let scratch = Scratch::new("test-overlap");
    scratch.write(
        "util/src/main.rs",
        "fn main() {\n    println!(\"{}\", util::greet());\n}\n",
    );
    let test = "#[test]\nfn marks() {\n    \
                let out = std::process::Command::new(env!(\"CARGO_BIN_EXE_util\")).output().unwrap();\n    \
                assert_eq!(out.stdout, b\"hi\\n\");\n    \
                std::fs::create_dir_all(\"../target\").unwrap();\n    \
                std::fs::write(\"../target/mark\", \"\").unwrap();\n}\n";
    scratch.write("util/tests/main.rs", test);
    let script = "fn main() {\n    for _ in 0..400 {\n        if std::path::Path::new(\"../target/mark\").exists() {\n            \
                  return;\n        }\n        std::thread::sleep(std::time::Duration::from_millis(50));\n    }\n    \
                  panic!(\"no test of util ran during the build\");\n}\n";
    scratch.write("app/build.rs", script);
    age(&scratch.0);
    let ran = scratch.sr(&["test", "--set", "jobs=4"]);
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert_eq!(ran.status.code(), Some(0), "{stderr}");
    assert!(stderr.ends_with(" · 1 test passed\n"), "{stderr}");
}

/// A fixture ends its commands on drop. The next run ends the commands that an interrupted test left.
/// This catches a build that keeps the checkout's admission after its test ends.
/// Each inner run starts a build script that writes a mark and waits. The first run exits before its fixture drops.
/// Both builds must close their inherited pipes within one minute.
#[test]
fn a_test_ends_each_sr_that_it_started() {
    let name = "test::a_test_ends_each_sr_that_it_started";
    let minute = std::time::Duration::from_secs(60);
    if let Some(release) = std::env::var_os("SUBROSA_TEST_LEFT") {
        let scratch = Scratch::new("left");
        let started = scratch.0.join("store/started");
        let script = format!(
            "fn main() {{\n    let gate = std::fs::File::open({release:?}).unwrap();\n    \
             std::fs::write({started:?}, []).unwrap();\n    gate.lock_shared().unwrap();\n}}\n"
        );
        scratch.write("app/build.rs", &script);
        #[expect(
            clippy::zombie_processes,
            reason = "the run ends while its build runs, and its fixture ends it"
        )]
        let mut build = scratch
            .command(&["build"])
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        while !started.exists() {
            assert!(
                build.try_wait().unwrap().is_none() && start.elapsed() < minute,
                "the build script does not start"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if std::env::var_os("SUBROSA_TEST_STOP").is_some() {
            std::process::exit(0);
        }
        return;
    }
    let gate = std::env::temp_dir().join(format!("sr-left-{}.lock", std::process::id()));
    let release = fs::File::create(&gate).unwrap();
    release.lock().unwrap();
    let run = |stop: bool| {
        let mut inner = Command::new(std::env::current_exe().unwrap());
        inner
            .args(["--exact", name, "--test-threads", "1"])
            .env("SUBROSA_TEST_LEFT", &gate)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if stop {
            inner.env("SUBROSA_TEST_STOP", "1");
        }
        let mut child = inner.spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let (done, closed) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // A timed-out test can drop its receiver before the build closes its pipe.
            drop(done.send(std::io::copy(&mut output, &mut std::io::sink())));
        });
        assert_eq!(exit_of(child, name).code(), Some(0), "{name}");
        if stop && cfg!(unix) {
            std::io::Write::write_all(&mut input, b"?").expect("the interrupted fixture leaves its build alive");
        }
        closed
    };
    // EOF identifies the original build even when Windows gives its process ID to another program.
    let builds = [run(true), run(false)];
    let start = std::time::Instant::now();
    let closed = builds.map(|build| build.recv_timeout(minute.saturating_sub(start.elapsed())));
    drop(release);
    fs::remove_file(gate).unwrap();
    for result in closed {
        result.expect("an sr build outlived its run").unwrap();
    }
}

/// Waits until the flush of each operation of `store` removed its mark, and then until no pending record of a handoff
/// of `store` stays. The record of a mark goes after the mark, at the end of its batch. A batch that fails keeps each
/// record of it. The wait takes no lock of a mark: a second journal of a mark holds that lock until its service ends.
pub(super) fn settled(store: &Path) {
    let start = std::time::Instant::now();
    let wait = |left: &str| {
        assert!(start.elapsed() < std::time::Duration::from_secs(60), "{left}");
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    while fs::read_dir(store.join("tmp")).is_ok_and(|marks| marks.count() != 0) {
        wait("the flush of an operation leaves its mark");
    }
    while !pending_handoffs(store).is_empty() {
        wait("a pending record stays after its mark: a batch failed");
    }
}

/// Contract: `sr bench` builds the benches in the `bench` profile and runs each one alone
/// after the build, with `--bench` before the words after `--`, as `cargo bench` gives them. The output of each bench
/// prints, also when it passed. Catches benches that run at once, a bench that runs during the build, and a lost
/// `--bench`. Oracle: each bench takes a lock file, which a second bench at once cannot create, and the build script of
/// `zslow`, whose bench comes last, fails when a bench ran before its end. The benches of `util` link first.
#[test]
fn own_machine_sr_bench_runs_each_bench_alone_after_the_build() {
    let scratch = Scratch::new("bench");
    let root = format!(
        "[workspace]\nmembers = [\"util\", \"app\", \"zslow\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    let bench = "#![feature(test)]\nextern crate test;\n\nuse std::io::Write;\n\n#[bench]\nfn alone(b: &mut test::Bencher) {\n    \
                 std::fs::create_dir_all(\"../target\").unwrap();\n    std::fs::write(\"../target/ran\", \"\").unwrap();\n    \
                 let lock = std::fs::File::create_new(\"../target/lock\").expect(\"another bench runs\");\n    \
                 let args: Vec<String> = std::env::args().skip(1).collect();\n    \
                 let mut runs = std::fs::OpenOptions::new().create(true).append(true).open(\"../target/runs\").unwrap();\n    \
                 runs.write_all(format!(\"{}\\n\", args.join(\" \")).as_bytes()).unwrap();\n    \
                 std::thread::sleep(std::time::Duration::from_millis(300));\n    b.iter(|| 1);\n    drop(lock);\n    \
                 std::fs::remove_file(\"../target/lock\").unwrap();\n}\n";
    let benches = "\n[crates.a]\nkind = \"bench\"\npath = \"benches/a.rs\"\nharness = true\n\n\
                   [crates.b]\nkind = \"bench\"\npath = \"benches/b.rs\"\nharness = true\n";
    scratch.write("util/subrosa.toml", &format!("[package]\nname = \"util\"\n{benches}"));
    scratch.write("util/benches/a.rs", bench);
    scratch.write("util/benches/b.rs", bench);
    let slow = "[package]\nname = \"zslow\"\n\n[crates.z]\nkind = \"bench\"\npath = \"benches/z.rs\"\nharness = true\n";
    scratch.write("zslow/subrosa.toml", slow);
    scratch.write("zslow/src/lib.rs", "");
    scratch.write("zslow/benches/z.rs", bench);
    let script = "fn main() {\n    std::thread::sleep(std::time::Duration::from_millis(1500));\n    \
                  assert!(!std::path::Path::new(\"../target/ran\").exists(), \"a bench ran during the build\");\n}\n";
    scratch.write("zslow/build.rs", script);
    age(&scratch.0);
    let ran = scratch.sr(&["bench", "--", "alone"]);
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert_eq!(ran.status.code(), Some(0), "{stderr}");
    for (name, package) in [("a", "util"), ("b", "util"), ("z", "zslow")] {
        let header = format!("Output of the bench `{name}` of `{package}` (exit 0):\n");
        let output = stderr.split_once(&header).map(|(_, output)| output);
        assert!(
            output.is_some_and(|output| output.contains("test alone ... bench:")),
            "{stderr}"
        );
    }
    assert!(stderr.ends_with(" · 3 benchmarks passed\n"), "{stderr}");
    let runs = fs::read_to_string(scratch.0.join("target/runs")).unwrap();
    assert_eq!(runs, "--bench alone\n".repeat(3));
}

/// Contract: the list of a libtest binary is a note of the store, keyed by the digest of
/// the binary, its harness, and its runner. A warm `sr test` of an unchanged binary starts no list and gives the case
/// records of the run that listed it. A changed binary lists again, and an unchanged binary beside it does not. A note
/// that does not validate costs one list and never gives an empty inventory. Catches a list in each run, a note that a
/// changed binary reuses, so that it keeps its old cases, and a corrupt note read as no cases. Oracle: the process spans
/// of the trace, by hand: a run of each case of the two binaries `app` (one case of the binary, and two, then three, of
/// the test crate), one more span of `app` for each binary that has no valid note, and the compile of the changed test
/// crate.
#[test]
fn a_test_binary_lists_its_cases_once_for_each_digest() {
    let scratch = Scratch::new("test-inventory");
    // Reuse is off, so each case of a run starts its process, and the spans count the lists.
    let root = format!(
        "[workspace]\nmembers = [\"app\"]\n\n[toolchain]\nchannel = \"{}\"\n\n[test]\nreuse = false\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write("app/subrosa.toml", "[package]\nname = \"app\"\n");
    scratch.write("app/src/main.rs", "fn main() {}\n\n#[test]\nfn unit() {}\n");
    let cases = "#[test]\nfn one() {}\n\n#[test]\nfn two() {}\n";
    scratch.write("app/tests/main.rs", cases);
    age(&scratch.0);
    let trace = scratch.0.with_extension("trace.json");
    // The case records of a run, and its process spans: of `app`, of `rustc`, and of each program but `env`.
    let run = || {
        let output = scratch.sr(&["--trace", trace.to_str().unwrap(), "--format", "json", "test"]);
        assert_eq!(output.status.code(), Some(0));
        let stdout = String::from_utf8(output.stdout).unwrap();
        // A case record up to the status of its process, whose microseconds vary.
        let cases: Vec<String> = (stdout.lines())
            .filter(|line| line.starts_with("{\"type\":\"case\""))
            .filter_map(|line| line.split(",\"status\"").next().map(str::to_owned))
            .collect();
        let text = fs::read_to_string(&trace).unwrap();
        // A process span takes the name of the file of its program, with the suffix of an executable of the host. A
        // test binary runs as `<stem>-<hex>`.
        let files: Vec<&str> = (text.split("\"name\":\"").skip(1))
            .filter_map(|rest| rest.split_once('"'))
            .filter(|(_, after)| after.starts_with(",\"cat\":\"process\""))
            .filter_map(|(file, _)| file.strip_suffix(std::env::consts::EXE_SUFFIX))
            .collect();
        let spans = |name: &str| files.iter().filter(|file| file.split('-').next() == Some(name)).count();
        let all = text.matches("\"cat\":\"process\"").count() - spans("env");
        (cases, [spans("app"), spans("rustc"), all])
    };
    let (cold, [listed_and_ran, ..]) = run();
    assert_eq!(listed_and_ran, 5);
    let (warm, spans) = run();
    assert_eq!((&warm, spans), (&cold, [3, 0, 3]));
    scratch.write("app/tests/main.rs", &format!("{cases}\n#[test]\nfn three() {{}}\n"));
    // The store links the binary of subrosa, so only the edited file ages: the other tests of this binary run that subrosa.
    age(&scratch.0.join("app/tests/main.rs"));
    let (mut changed, spans) = run();
    // The list of libtest is in the order of the names.
    let one = cold.iter().find(|case| case.contains("\"name\":\"one\"")).unwrap();
    let mut expected: Vec<String> = cold
        .iter()
        .cloned()
        .chain([one.replace("\"one\"", "\"three\"")])
        .collect();
    expected.sort();
    changed.sort();
    assert_eq!((&changed, spans), (&expected, [5, 1, 6]));
    let notes = scratch.0.join("store").join("lists-v1");
    for note in fs::read_dir(&notes).unwrap().flatten() {
        fs::write(note.path(), b"not a note").unwrap();
    }
    let (mut relisted, spans) = run();
    relisted.sort();
    assert_eq!((&relisted, spans), (&expected, [6, 0, 6]));
}

/// Contract: the `runner` of a `[target]` entry starts each process of each test of
/// its target: the list of a libtest binary, each of its cases, a custom harness, and, through rustdoc, each doctest. It
/// gets its arguments, then the binary, then the arguments of the run. Its program is a path from the root, or a name
/// alone, which each start finds in `PATH`, as Cargo does. The identity of the runner, by the content of its
/// program and its arguments, keys the list of each binary: a warm run starts no list, and another runner lists again.
/// It also starts the program of `sr run`: its arguments, then the path of the program, then the arguments after `--`,
/// and subrosa exits with its code. Catches a test or a program of `sr run` that starts with no runner, a lost argument
/// of the runner, a list that another runner reuses, a doctest that rustdoc starts with no runner, a name that `PATH`
/// does not find, and a runner that fails because the user has no right to read it. Oracle: the
/// runner `wrap` writes its mark, the stem of each program that it starts, and the arguments of that program, by hand
/// from the rules: the binaries of `util` and `app` list, `greets` runs with `--exact`, and the custom harness runs
/// with no argument. rustdoc merges the doctests of edition 2024 into `rust_out`, which it runs through the runner
/// once, as `cargo test --doc` of Cargo 1.99.1 with the same runner does: a run of doctests that no name selects lists
/// none. `cargo run` starts its program through the runner with the path of the program below the working directory
/// (`Compilation::target_process`).
#[test]
fn the_runner_of_a_target_starts_each_test() {
    let scratch = Scratch::new("test-runner");
    let root = format!(
        "[workspace]\nmembers = [\"util\", \"app\", \"wrap\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    let wrap = "use std::io::Write;\n\nfn main() {\n    let mut args = std::env::args().skip(1);\n    \
                let (mark, program) = (args.next().unwrap(), args.next().unwrap());\n    \
                let rest: Vec<String> = args.collect();\n    \
                let stem = std::path::Path::new(&program).file_stem().unwrap().to_string_lossy().into_owned();\n    \
                let path = std::env::var(\"RUNS\").unwrap();\n    \
                let mut runs = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();\n    \
                let stem = stem.split('-').next().unwrap();\n    \
                runs.write_all(format!(\"{mark} {stem} {}\\n\", rest.join(\" \")).as_bytes()).unwrap();\n    \
                let status = std::process::Command::new(&program).args(&rest).status().unwrap();\n    \
                std::process::exit(status.code().unwrap_or(1));\n}\n";
    scratch.write("wrap/src/main.rs", wrap);
    // The program of `sr run`: it prints its arguments, then exits with 3.
    let hello = "fn main() {\n    println!(\"{}\", std::env::args().collect::<Vec<_>>().join(\" \"));\n    \
                 std::process::exit(3);\n}\n";
    scratch.write("wrap/src/hello.rs", hello);
    scratch.write(
        "wrap/subrosa.toml",
        "[package]\nname = \"wrap\"\n\n[crates.wrap]\nkind = \"bin\"\ntest = false\n\n\
         [crates.hello]\nkind = \"bin\"\npath = \"src/hello.rs\"\ntest = false\n",
    );
    let library = "/// ```\n/// assert_eq!(util::greet(), \"hi\");\n/// ```\npub fn greet() -> &'static str {\n    \"hi\"\n}\n\n\
                   #[test]\nfn greets() {\n    assert_eq!(greet(), \"hi\");\n}\n";
    scratch.write("util/src/lib.rs", library);
    let custom = "[crates.custom]\nkind = \"test\"\npath = \"tests/custom.rs\"\nharness = false\n";
    scratch.write(
        "app/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\nutil = true\n\n{custom}"),
    );
    scratch.write("app/tests/custom.rs", "fn main() {}\n");
    age(&scratch.0);
    let built = scratch.sr(&["build", "-p", "wrap"]);
    assert_eq!(built.status.code(), Some(0));
    let runs = scratch.0.join("target").join("runs");
    let program = format!("target/debug/wrap{}", std::env::consts::EXE_SUFFIX);
    // A directory of `PATH` that holds the runner `named`, which the user can start and not read, as `sudo` on macOS.
    let bin = scratch.0.join("bin");
    let named = bin.join(format!("named{}", std::env::consts::EXE_SUFFIX));
    fs::create_dir(&bin).unwrap();
    fs::copy(scratch.0.join(&program), &named).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&named, std::os::unix::fs::PermissionsExt::from_mode(0o111)).unwrap();
    let host = std::env::var_os("PATH").unwrap();
    let search = std::env::join_paths([bin].into_iter().chain(std::env::split_paths(&host))).unwrap();
    let command = |args: &[&str]| {
        let mut command = scratch.command(args);
        command.env("RUNS", &runs).env("PATH", &search);
        command
    };
    // The exit code of `sr test` with the runner that writes `mark`, then each line that the runner wrote, in order.
    let test = |program: &str, mark: &str| {
        let entry = format!("\n[target.\"cfg(all())\"]\nrunner = [\"{program}\", \"{mark}\"]\n");
        scratch.write("subrosa.toml", &format!("{root}{entry}"));
        let output = command(&["test"]).output().unwrap();
        let mut lines: Vec<String> = (fs::read_to_string(&runs).unwrap_or_default().lines())
            .map(|line| line.trim_end().to_owned())
            .collect();
        lines.sort();
        fs::remove_file(&runs).unwrap_or_default();
        (output.status.code(), lines)
    };
    let ran = ["a custom", "a rust_out", "a util --exact greets"].map(str::to_owned);
    let listed = ["a app --list --format terse", "a util --list --format terse"].map(str::to_owned);
    let mut cold = [&ran[..], &listed[..]].concat();
    cold.sort();
    assert_eq!(test(&program, "a"), (Some(0), cold.clone()));
    assert_eq!(test(&program, "a"), (Some(0), ran.to_vec()));
    let other: Vec<String> = cold.iter().map(|line| line.replacen('a', "b", 1)).collect();
    assert_eq!(test("named", "b"), (Some(0), other));
    let run = command(&["run", "--bin", "hello", "--", "x", "y"]).output().unwrap();
    let path = Path::new("target")
        .join("debug")
        .join(format!("hello{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(
        (run.status.code(), String::from_utf8(run.stdout).unwrap()),
        (Some(3), format!("{} x y\n", path.display()))
    );
    assert_eq!(fs::read_to_string(&runs).unwrap_or_default(), "b hello x y\n");
}

/// Contract: `sr test` builds and runs a crate with `requires` only in a
/// context that enables each feature that it names. `cargo test` does the same with `required-features`. A crate that
/// stays out gets the warning SR5033, which names the feature. Catches a test crate that `sr test` builds without its
/// feature, one that stays out when the request enables the feature, and one that disappears with no message. Oracle:
/// `cargo test -p util` and `cargo test -p util --features slow` on this fixture, by hand. The first runs only `fast`,
/// and the second runs `fast` and `slow`. `slow` does not compile without its feature, so a build of it fails the run.
#[test]
fn sr_test_runs_a_crate_with_requires_only_where_its_features_are_on() {
    let scratch = Scratch::new("test-requires");
    let manifest = "[package]\nname = \"util\"\n\n[features]\nslow = []\n\n\
                    [crates.slow]\nkind = \"test\"\npath = \"tests/slow.rs\"\nrequires = [\"slow\"]\n";
    scratch.write("util/subrosa.toml", manifest);
    scratch.write("util/src/lib.rs", "#[test]\nfn fast() {}\n");
    let gated = "#[cfg(not(feature = \"slow\"))]\ncompile_error!(\"no feature `slow`\");\n\n#[test]\nfn slow() {}\n";
    scratch.write("util/tests/slow.rs", gated);
    age(&scratch.0);
    // The crate, the name, and the outcome of each case of a run, then the code, the message, and the notes of each
    // warning.
    let cases = |features: &[&str]| {
        let output = scratch.sr(&[&["--format", "json", "test", "-p", "util"], features].concat());
        assert_eq!(output.status.code(), Some(0));
        let stdout = String::from_utf8(output.stdout).unwrap();
        let mut cases: Vec<String> = (records(&stdout, "case").into_iter().map(Json::parse))
            .map(|case| ["crate", "name", "outcome"].map(|key| case.get(key).text()).join(" "))
            .collect();
        cases.sort();
        let warnings: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .map(|warning| {
                let notes = warning.get("notes").texts().join(" ");
                format!(
                    "{} {} · {notes}",
                    warning.get("code").text(),
                    warning.get("message").text()
                )
            })
            .collect();
        (cases, warnings)
    };
    let skipped = "SR5033 the test `slow` of `util` did not build or run · its `requires` names `slow`, which the \
                   request does not enable";
    assert_eq!(
        cases(&[]),
        (vec!["util fast passed".to_owned()], vec![skipped.to_owned()])
    );
    assert_eq!(
        cases(&["-F", "slow"]),
        (
            vec!["slow slow passed".to_owned(), "util fast passed".to_owned()],
            vec![]
        )
    );
}

/// SR5077 repeats the failed case in its own crate. A name alone must still find both cases.
/// A broken integration test would stop the developer from checking the library fix.
#[test]
fn a_failure_repeats_only_the_named_test_binary() {
    let scratch = Scratch::new("test-repeat");
    scratch.root(&["util"], "");
    scratch.write("util/src/lib.rs", "#[test]\nfn same() { panic!() }\n");
    scratch.write("util/tests/main.rs", "#[test]\nfn same() {}\n");
    let (code, stdout) = scratch.sr_in("first", &["--format", "json", "test", "test:same", "--seed", "1"]);
    let cases = super::case_fields(&stdout, ["kind", "name", "outcome"]);
    assert_eq!(code, Some(1), "{stdout}");
    assert_eq!(cases, ["lib same failed", "test same passed"]);
    let diagnostics = diagnostics_of(&stdout);
    let failure = diagnostics
        .iter()
        .find(|line| line.get("code").text() == "SR5077")
        .unwrap();
    let help = failure.get("help").texts();
    assert_eq!(
        help,
        ["run it again with `sr test -p util crate:util kind:lib test:same --seed 0000000000000001`"]
    );

    scratch.write("util/src/lib.rs", "#[test]\nfn same() {}\n");
    scratch.write("util/tests/main.rs", "compile_error!(\"unrelated\");\n");
    let mut args = vec!["--format", "json"];
    args.extend(help[0].split('`').nth(1).unwrap().split_whitespace().skip(1));
    let (code, stdout) = scratch.sr_in("first", &args);
    assert_eq!(code, Some(0), "{stdout}");
    let build = Json::parse(records(&stdout, "build")[0]);
    assert_eq!(build.get("compiled"), &Json::Number(1), "{stdout}");
    assert_eq!(
        super::case_fields(&stdout, ["kind", "name", "outcome"]),
        ["lib same passed"]
    );
}

/// Contract: the words of `sr test` before `--` select its tests. `package:`,
/// `crate:`, and `test:` take a pattern of the whole name, where `*` stands for any text, `kind:` takes a kind or
/// `doctest`, and each other word takes each test whose name holds it. Terms of one key take a test when one of them
/// does, and terms of two keys when both do. `!` before a term keeps out what it takes. The plan holds only the crates
/// whose tests the words can take, so a crate that they keep out never builds. Each case of a selected crate that they
/// do not select is filtered, and rustdoc runs only the doctests that they select, as `cargo test <word>` does. Words
/// that select no test fail the run with SR5047, and a word that is no term is SR0004. Catches a selector that runs
/// each test, a crate or a kind that builds or runs the other crates, a case that runs against the words, a doctest
/// that they do not select and that fails the run, an exclusion that keeps a test, and a typo that passes with no test.
/// Oracle: the fixture, by hand: the test crate of `broken` and its doctest `bad` do not compile, so each run that
/// builds or runs them fails.
#[test]
fn sr_test_runs_the_tests_that_its_words_select() {
    let scratch = Scratch::new("test-select");
    let root = format!(
        "[workspace]\nmembers = [\"util\", \"app\", \"broken\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    let library = "/// ```\n/// assert_eq!(app::one(), 1);\n/// ```\npub fn one() -> u32 {\n    1\n}\n\n\
                   #[test]\nfn lib_one() {}\n";
    scratch.write("app/src/lib.rs", library);
    let suite = "#[test]\nfn parse_one() {}\n\n#[test]\nfn parse_two() {}\n\n#[test]\nfn render() {}\n";
    scratch.write("app/tests/main.rs", suite);
    scratch.write(
        "util/src/lib.rs",
        "pub fn greet() -> &'static str {\n    \"hi\"\n}\n\n#[test]\nfn greets() {}\n",
    );
    scratch.write("broken/subrosa.toml", "[package]\nname = \"broken\"\n");
    // Of the doctests of `broken`, `bad` does not compile.
    let doctests = "/// ```\n/// assert_eq!(broken::fine(), 1);\n/// ```\npub fn fine() -> u32 {\n    1\n}\n\n\
                    /// ```\n/// let _: u32 = \"no number\";\n/// ```\npub fn bad() {}\n";
    scratch.write("broken/src/lib.rs", doctests);
    scratch.write(
        "broken/tests/main.rs",
        "#[test]\nfn broken() {\n    let _: u32 = \"no number\";\n}\n",
    );
    age(&scratch.0);
    // The exit code, each diagnostic of subrosa as `<code> <message>`, and each case record of a run with `words`, as
    // `<package> <crate> <kind> <name> <outcome>`, sorted. A message of rustc has no severity.
    let test = |words: &[&str]| {
        let output = scratch.sr(&[&["--format", "json", "test"], words].concat());
        let records: Vec<Json> = (String::from_utf8(output.stdout).unwrap().lines())
            .map(Json::parse)
            .collect();
        let of = |kind: &str, keys: &[&str]| -> Vec<String> {
            let ours = |record: &&Json| {
                record.get("type").text() == kind && (kind != "diagnostic" || !record.get("severity").text().is_empty())
            };
            let mut lines: Vec<String> = (records.iter().filter(ours))
                .map(|record| {
                    (keys.iter().map(|key| record.get(key).text()))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect();
            lines.sort();
            lines
        };
        let cases = of("case", &["package", "crate", "kind", "name", "outcome"]);
        let diagnostics = of("diagnostic", &["code", "message"]);
        (output.status.code(), diagnostics, cases)
    };
    let doctests = [
        ("<doctest>", "app/src/lib.rs - one (line 1)"),
        ("<fine>", "broken/src/lib.rs - fine (line 1)"),
        ("<bad>", "broken/src/lib.rs - bad (line 8)"),
    ];
    let sorted = |lines: &[&str]| {
        let name = |line: &str| {
            (doctests.iter()).fold(line.to_owned(), |line, (mark, name)| {
                line.replace(mark, &name.replace('/', std::path::MAIN_SEPARATOR_STR))
            })
        };
        let mut lines: Vec<String> = lines.iter().map(|line| name(line)).collect();
        lines.sort();
        lines
    };
    let none: Vec<String> = Vec::new();
    let suite = sorted(&[
        "app app test parse_one passed",
        "app app test parse_two passed",
        "app app test render passed",
    ]);
    assert_eq!(test(&["kind:test", "!package:broken"]), (Some(0), none.clone(), suite));
    let parse = sorted(&[
        "app app lib lib_one filtered",
        "app app lib <doctest> filtered",
        "app app test parse_one passed",
        "app app test parse_two passed",
        "app app test render filtered",
        "util util lib greets filtered",
    ]);
    assert_eq!(test(&["parse", "!package:broken"]), (Some(0), none.clone(), parse));
    let kept = sorted(&[
        "app app test parse_one passed",
        "app app test parse_two passed",
        "app app test render filtered",
    ]);
    assert_eq!(
        test(&["kind:test", "!test:render", "!package:broken"]),
        (Some(0), none.clone(), kept)
    );
    let doctest = sorted(&["app app lib <doctest> passed"]);
    assert_eq!(
        test(&["kind:doctest", "!package:broken"]),
        (Some(0), none.clone(), doctest)
    );
    // rustdoc runs only the doctest that the words take, as under `cargo test fine`, so `bad` does not fail the run.
    let fine = sorted(&[
        "app app lib <doctest> filtered",
        "app app lib lib_one filtered",
        "broken broken lib <bad> filtered",
        "broken broken lib <fine> passed",
        "util util lib greets filtered",
    ]);
    assert_eq!(test(&["fine", "!kind:test"]), (Some(0), none.clone(), fine));
    let filtered = sorted(&[
        "app app lib <doctest> filtered",
        "broken broken lib <bad> filtered",
        "broken broken lib <fine> filtered",
    ]);
    assert_eq!(
        test(&["kind:doctest", "test:nothing"]),
        (
            Some(1),
            sorted(&["SR5047 `kind:doctest test:nothing` selects no test"]),
            filtered
        )
    );
    let util = sorted(&["util util lib greets passed"]);
    let words = ["crate:ut*", "package:none", "package:util", "test:gree*"];
    assert_eq!(test(&words), (Some(0), none, util));
    // The words build `broken` when they can take a test of it.
    let (code, diagnostics, _) = test(&["kind:test"]);
    let failed = sorted(&["SR5003 build failed · 1 crate had errors (broken)"]);
    assert_eq!((code, diagnostics), (Some(1), failed));
    let unknown = scratch.sr(&["test", "kind:nope"]);
    let stderr = String::from_utf8_lossy(&unknown.stderr);
    assert_eq!(unknown.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.starts_with("error[SR0004]: `kind:nope` is no selector of tests"),
        "{stderr}"
    );
}

/// Contract: `[test] select` of the root manifest holds the words of a run of tests whose command line has none, so a
/// project leaves out the tests that need a laboratory. A crate of which the words take no test does not build. The
/// summary counts the tests and the test crates that they leave out. `sr ci`, its shards, and a bundle run the same
/// tests. Words on the command line replace the key. A key of `!` terms alone can leave out each test of a package, and
/// another term that takes no test is SR5047. Catches a test of the laboratory that fails a passing project, a second run
/// that loses the key with the saved state, a run that says nothing of what it left out, a shard or a bundle that runs
/// other tests, a command line that cannot reach a test of the laboratory, and a typo that passes with no test. Oracle:
/// the fixture, by hand: `needs_a_lab` fails, and the test crate of `lab` does not compile. `lab` has two test crates,
/// and the doctests of its library count as a third.
#[test]
fn a_project_leaves_out_the_tests_of_its_key_select() {
    let scratch = Scratch::new("test-select-key");
    let root = |select: &str| {
        let more = format!("\n[policy]\nrequired = [\"test\"]\n\n[test]\nselect = [{select}]\n");
        manifest(&["util", "lab"], &more)
    };
    scratch.write("subrosa.toml", &root("\"!package:lab\", \"!test:needs_a_lab\""));
    scratch.write("util/src/lib.rs", "pub fn greet() {}\n");
    scratch.write(
        "util/tests/main.rs",
        "#[test]\nfn works() {}\n\n#[test]\nfn needs_a_lab() {\n    panic!(\"no laboratory\");\n}\n",
    );
    scratch.write("lab/subrosa.toml", "[package]\nname = \"lab\"\n");
    scratch.write("lab/src/lib.rs", "");
    scratch.write(
        "lab/tests/main.rs",
        "#[test]\nfn broken() {\n    let _: u32 = \"no number\";\n}\n",
    );
    scratch.write(".gitignore", "/store/\n/target/\n");
    let kept = ["util needs_a_lab filtered", "util works passed"].map(str::to_owned);
    // The second run reads the key from the saved state.
    for _ in 0..2 {
        let (code, cases, _, diagnostics) = replacing(&scratch, &["test"]);
        assert_eq!((code, &cases[..], &diagnostics[..]), (Some(0), &kept[..], &[][..]));
    }
    let shown = String::from_utf8(scratch.sr(&["test"]).stderr).unwrap();
    let summary = " · `[test] select` left out 1 test and 3 test crates\n";
    assert!(shown.ends_with(summary), "{shown}");
    let (code, cases, _, _) = replacing(&scratch, &["test", "-p", "util", "test:needs_a_lab"]);
    let lab = ["util needs_a_lab failed", "util works filtered"].map(str::to_owned);
    assert_eq!((code, &cases[..]), (Some(1), &lab[..]));
    let (code, cases, started, diagnostics) = replacing(&scratch, &["test", "-p", "lab"]);
    let none: Vec<String> = Vec::new();
    assert_eq!(
        (code, cases, started, diagnostics),
        (Some(0), none.clone(), none.clone(), none)
    );
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    let ([_, shard, whole], code) = partitioned(&scratch, &[]);
    assert_eq!(code, Some(0), "{whole}");
    let bundle = scratch.0.with_extension("tar");
    let bundle = bundle.to_str().unwrap();
    let (code, planned) = scratch.sr_in("whole", &["test", "--bundle", bundle, "--format", "json"]);
    assert_eq!(code, Some(0), "{planned}");
    let (code, bundled) = scratch.sr_in("whole", &["test", "--run-bundle", bundle, "--format", "json"]);
    assert_eq!(code, Some(0), "{bundled}");
    for stdout in [&shard, &whole, &bundled] {
        assert_eq!(case_outcomes(stdout), kept, "{stdout}");
    }
    scratch.write("subrosa.toml", &root("\"package:nope\""));
    let typo = scratch.sr(&["test"]);
    let stderr = String::from_utf8_lossy(&typo.stderr);
    let error = "error[SR5047]: `package:nope` of `[test] select` selects no test\n";
    assert_eq!(
        (typo.status.code(), stderr.contains(error)),
        (Some(1), true),
        "{stderr}"
    );
}

/// Contract (Cargo parity, `cargo test --no-run`): `sr test --no-run` builds each test binary that its words select and
/// runs no test, so its exit status is that of the build. A doctest compiles only when it runs, so none builds. An
/// option of a run is SR0005. Catches a `--no-run` that runs a test or a doctest, a build that leaves out a selected
/// test binary, and a `--junit` that writes an empty report. Oracle: the fixture, by hand: each test of `app` fails, its
/// doctest and the test crate of `broken` do not compile.
#[test]
fn sr_test_no_run_builds_the_selected_tests_and_runs_none() {
    let scratch = Scratch::new("test-no-run");
    let root = format!(
        "[workspace]\nmembers = [\"util\", \"app\", \"broken\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    let library = "/// ```\n/// let _: u32 = \"no number\";\n/// ```\npub fn one() {}\n\n\
                   #[test]\nfn fails() {\n    panic!(\"ran\");\n}\n";
    scratch.write("app/src/lib.rs", library);
    scratch.write("app/tests/main.rs", "#[test]\nfn fails() {\n    panic!(\"ran\");\n}\n");
    scratch.write("broken/subrosa.toml", "[package]\nname = \"broken\"\n");
    scratch.write("broken/src/lib.rs", "pub fn fine() {}\n");
    scratch.write(
        "broken/tests/main.rs",
        "#[test]\nfn broken() {\n    let _: u32 = \"no number\";\n}\n",
    );
    age(&scratch.0);
    // The exit code, each diagnostic of subrosa as `<code> <message>`, and the count of case records.
    let test = |words: &[&str]| {
        let output = scratch.sr(&[&["--format", "json", "test", "--no-run"], words].concat());
        let records: Vec<Json> = (String::from_utf8(output.stdout).unwrap().lines())
            .map(Json::parse)
            .collect();
        let diagnostics: Vec<String> = (records.iter())
            .filter(|record| record.get("type").text() == "diagnostic" && !record.get("severity").text().is_empty())
            .map(|record| format!("{} {}", record.get("code").text(), record.get("message").text()))
            .collect();
        let cases = (records.iter())
            .filter(|record| record.get("type").text() == "case")
            .count();
        (output.status.code(), diagnostics, cases)
    };
    assert_eq!(test(&["!package:broken"]), (Some(0), Vec::new(), 0));
    let compiled = scratch.sr(&["test", "--no-run", "!package:broken"]);
    let stderr = String::from_utf8_lossy(&compiled.stderr);
    assert_eq!(compiled.status.code(), Some(0), "{stderr}");
    assert!(
        stderr
            .lines()
            .any(|line| line.starts_with("build        passed ") && line.contains("profile test")),
        "{stderr}"
    );
    let failed = vec!["SR5003 build failed · 1 crate had errors (broken)".to_owned()];
    assert_eq!(test(&[]), (Some(1), failed, 0));
    let junit = scratch.sr(&["test", "--no-run", "--junit", "report.xml"]);
    let stderr = String::from_utf8_lossy(&junit.stderr);
    assert_eq!(junit.status.code(), Some(2), "{stderr}");
    let refused = "error[SR0005]: `--no-run` runs no test, and `--junit` works on a run";
    assert!(stderr.starts_with(refused), "{stderr}");
    assert!(!scratch.0.join("report.xml").exists());
}

/// Incomplete output has no test outcome. An escaped pipe writer must not turn the previous pass into a failure.
#[cfg(unix)]
#[test]
fn an_incomplete_capture_preserves_the_last_test_outcome() {
    let scratch = Scratch::new("incomplete-case");
    let args = ["test", "-p", "util", "--", "--exact", "pipe"];
    let source = "util/tests/main.rs";
    scratch.write(source, "#[test]\nfn pipe() {}\n");
    let first = scratch.sr(&args);
    let result = String::from_utf8_lossy(&first.stderr);
    assert_eq!(first.status.code(), Some(0), "{result}");
    assert!(result.contains("1 test passed"), "{result}");
    scratch.write(
        source,
        r#"#[test]
fn pipe() {
    use std::{os::unix::process::CommandExt, process::{Command, Stdio}};
    unsafe extern "C" { fn setsid() -> i32; }
    let mut holder = Command::new("/bin/sleep");
    holder.arg("3").stdout(Stdio::null());
    // SAFETY: setsid takes no pointers and runs before exec.
    unsafe { holder.pre_exec(|| if setsid() == -1 { Err(std::io::Error::last_os_error()) } else { Ok(()) }); }
    let _child = holder.spawn().unwrap();
}
"#,
    );
    let incomplete = scratch.sr(&args);
    let error = String::from_utf8_lossy(&incomplete.stderr);
    assert_eq!(incomplete.status.code(), Some(1), "{error}");
    assert!(error.contains("output"), "{error}");
    scratch.write(
        source,
        "#[test]\nfn pipe() { panic!(\"a recorded pass must be filtered\"); }\n",
    );
    let filtered = scratch.sr(&["test", "-p", "util", "--failed", "--", "--exact", "pipe"]);
    assert_eq!(
        filtered.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&filtered.stderr)
    );
}

/// Contract: each run of `sr test` records the last outcome of each case of each run
/// unit, by its workspace, package, crate, kind, harness, target, profile, and features. So a rebuilt binary keeps its
/// history, and another profile keeps its own. `sr test --failed` runs only the cases whose last recorded outcome
/// failed. A run unit with no failed case starts no process. A run unit with no record runs each case, and SR5028 names
/// it. A case that a run filters keeps its record. The doctests of a library with a failed case run again. A `no_run`
/// doctest that ran has the name that `cargo test` prints, and one that did not run has the name of its list. Catches a
/// history that a rebuild loses, a release run that takes or replaces the history of the test profile, a `--failed` run
/// of a passed case, a run unit with no record that runs nothing, a filtered case recorded as passed, and a failed
/// doctest that `--failed` filters, because rustdoc splits its name at white space, or because its record holds the
/// mark of its name. Oracle: the fixture, by hand: `passes` passes, `fails` and the doctest fail until their fix, and
/// each case of the test crate appends its name to `RUNS`.
#[test]
fn sr_test_failed_runs_the_cases_that_failed_last() {
    let scratch = Scratch::new("test-failed");
    let root = format!(
        "[workspace]\nmembers = [\"app\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write("app/subrosa.toml", "[package]\nname = \"app\"\n");
    scratch.write("app/src/main.rs", "fn main() {}\n");
    let source = |fails: &str| {
        format!(
            "use std::io::Write;\n\nfn ran(name: &str) {{\n    let path = std::env::var(\"RUNS\").unwrap();\n    \
             let mut runs = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();\n    \
             runs.write_all(format!(\"{{name}}\\n\").as_bytes()).unwrap();\n}}\n\n\
             #[test]\nfn passes() {{\n    ran(\"passes\");\n}}\n\n#[test]\nfn fails() {{\n    ran(\"fails\");\n    {fails}\n}}\n"
        )
    };
    scratch.write("app/tests/main.rs", &source("panic!(\"until its fix\");"));
    let doctest = |value: &str| format!("/// ```no_run\n/// let x: u32 = {value};\n/// ```\npub fn f() {{}}\n");
    scratch.write("app/src/lib.rs", &doctest("\"until its fix\""));
    let target = scratch.0.join("target");
    fs::create_dir_all(&target).unwrap();
    let runs = target.join("runs");
    // The exit code, the warnings, and the case records of the test crate of a run, then the cases that ran.
    let test = |profile: &[&str]| {
        let mut command = scratch.command(&[&["--format", "json", "test", "--failed"], profile].concat());
        let output = command.env("RUNS", &runs).output().unwrap();
        let records: Vec<Json> = (String::from_utf8(output.stdout).unwrap().lines())
            .map(Json::parse)
            .collect();
        let of = |kind: &str, keys: [&str; 2]| -> Vec<String> {
            (records.iter().filter(|record| record.get("type").text() == kind))
                .map(|record| keys.map(|key| record.get(key).text()).join(" "))
                .collect()
        };
        // rustdoc omits the compile mark from the list that the selector reads.
        for record in records
            .iter()
            .filter(|line| line.get("code").text() == "SR5077" && line.get("message").text().contains("doctests"))
        {
            let term = "test:app/src/lib.rs*-*f*(line*1)".replace('/', std::path::MAIN_SEPARATOR_STR);
            let quote = if cfg!(windows) { '"' } else { '\'' };
            let command = format!("sr test -p app crate:app kind:doctest {quote}{term}{quote}");
            let help = record.get("help").texts();
            assert!(help[0].contains(&command), "{help:?}");
        }
        let cases: Vec<String> = of("case", ["name", "outcome"]);
        let ran = fs::read_to_string(&runs).unwrap_or_default();
        fs::remove_file(&runs).unwrap_or_default();
        (output.status.code(), of("diagnostic", ["code", "message"]), cases, ran)
    };
    let unrecorded =
        |named: &str| format!("SR5028 {named} has no recorded outcome, so `--failed` runs each of its tests");
    let (code, codes, cases, ran) = test(&[]);
    let unrecorded = [
        unrecorded("the library of `app`"),
        unrecorded("the doctests of `app`"),
        unrecorded("the binary `app` of `app`"),
        unrecorded("the test `app` of `app`"),
    ];
    // A doctest has the path of its file with the separator of the host. One that rustdoc only compiles has the name
    // that `cargo test` prints.
    let named = "app/src/lib.rs - f (line 1)".replace('/', std::path::MAIN_SEPARATOR_STR);
    let failed = |of: &str| {
        vec![
            format!("SR5077 `{named} - compile` of the doctests of `app` failed: exit 101"),
            "SR5077 `fails` of the test `app` of `app` failed: exit 101".to_owned(),
            format!("SR5017 test failed · 2 of {of} tests failed"),
        ]
    };
    let warned = [&unrecorded[..], &failed("3")].concat();
    let doctest_is = |outcome: &str| format!("{named} - compile {outcome}");
    let all = vec![
        doctest_is("failed"),
        "fails failed".to_owned(),
        "passes passed".to_owned(),
    ];
    assert_eq!((code, codes, cases, ran.lines().count()), (Some(1), warned, all, 2));
    let (code, codes, cases, ran) = test(&[]);
    let only = vec![
        doctest_is("failed"),
        "fails failed".to_owned(),
        "passes filtered".to_owned(),
    ];
    assert_eq!(
        (code, codes, cases, ran),
        (Some(1), failed("2"), only, "fails\n".to_owned())
    );
    // The release profile has no record yet, so each case runs, and the history of the test profile stays.
    scratch.write("app/tests/main.rs", &source(""));
    scratch.write("app/src/lib.rs", &doctest("1"));
    let (code, codes, cases, ran) = test(&["--release"]);
    let all = vec![
        doctest_is("passed"),
        "fails passed".to_owned(),
        "passes passed".to_owned(),
    ];
    assert_eq!(
        (code, codes, cases, ran.lines().count()),
        (Some(0), unrecorded.to_vec(), all, 2)
    );
    // The fix rebuilt the binary, and its history stays.
    let (code, codes, cases, ran) = test(&[]);
    let fixed = vec![
        doctest_is("passed"),
        "fails passed".to_owned(),
        "passes filtered".to_owned(),
    ];
    assert_eq!(
        (code, codes, cases, ran),
        (Some(0), vec![], fixed, "fails\n".to_owned())
    );
    let (code, codes, cases, ran) = test(&[]);
    let none = vec![
        format!("{named} filtered"),
        "fails filtered".to_owned(),
        "passes filtered".to_owned(),
    ];
    assert_eq!((code, codes, cases, ran), (Some(0), vec![], none, String::new()));
}

/// Contract: `sr test` builds each compile-fail case of a `ui` crate with a pass case, as
/// trybuild builds each case of such a set, so an error after monomorphization fails it. A case links the library, the
/// `[test-deps]`, and the features of the `requires` of the set. It compares the diagnostics with `<case>.stderr` in
/// the form of trybuild. An equal file passes, a changed message fails with its diff, a missing file fails with the
/// diagnostics, and a case that compiles fails. A failed case has the status SR5052, whose message gives the reason,
/// with the help of `--bless` where it writes the fix. Each `ui` crate records the last outcome of each of its cases,
/// so `--failed` compares only a case that failed last. `--bless` writes a file that is missing or differs, and its case
/// passes, and it refuses an expected file that is a link with SR1025. Each case gives its
/// line as it ends, and a set that its `requires` keeps out is one SR5033 line with the
/// count of its cases. rustc names the crate of each case as trybuild names it, which the expected file holds as
/// `$CRATE`. A case with a parse error, where rustc writes no dep-info, keeps its result. No diagnostic of a case
/// prints as a build error. A second run starts no rustc, and an edit of one case compiles that case alone. A pass case
/// runs. Catches a failed compile that fails the build or prints its errors, a case without the feature or the test
/// dependency (trybuild under subrosa loses each feature but the defaults), a failed compile that keeps no result, a
/// result that an edit of the case does not replace, a case with no line, a SR5033 line for each case, a crate of a
/// case that rustc names by its file, a case that only checks and so compiles where trybuild fails, a parse error that
/// loses its case, an expected file that a run does not read again, and a bless that replaces a link with a file.
/// Oracle: the expected files by hand from the
/// fixture and the rendering of rustc, in the form of the files of tokio `tests-build/tests/fail` at 75fef53d.
#[test]
fn sr_test_compares_each_compile_fail_case_with_its_expected_file() {
    let scratch = Scratch::new("test-ui");
    let manifest = "[package]\nname = \"util\"\n\n[features]\nfull = []\n\n[test-deps]\nhelper = { path = \"../helper\" }\n\n\
                    [crates.ui]\nkind = \"ui\"\nfail = [\"tests/ui/*.rs\"]\npass = [\"tests/pass/*.rs\"]\nrequires = [\"full\"]\n";
    scratch.write("util/subrosa.toml", manifest);
    let library = "pub fn greet() -> &'static str {\n    \"hi\"\n}\n\n#[cfg(feature = \"full\")]\n\
                   pub fn count() -> u32 {\n    1\n}\n";
    scratch.write("util/src/lib.rs", library);
    scratch.write(
        "helper/Cargo.toml",
        "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    scratch.write("helper/src/lib.rs", "pub fn help() -> u8 {\n    1\n}\n");
    // Without the feature or the test dependency, the first case fails with E0425 or E0433, which its file does not hold.
    scratch.write(
        "util/tests/ui/typed.rs",
        "fn main() {\n    let _: () = (util::count(), helper::help());\n}\n",
    );
    let typed = "error[E0308]: mismatched types\n --> tests/ui/typed.rs:2:17\n  |\n\
                 2 |     let _: () = (util::count(), helper::help());\n  \
                 |            --   ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ expected `()`, found `(u32, u8)`\n  |            |\n  \
                 |            expected due to this\n  |\n  = note: expected unit type `()`\n                 \
                 found tuple `(u32, u8)`\n";
    scratch.write("util/tests/ui/typed.stderr", typed);
    let unknown = "fn main() {\n    util::missing();\n}\n";
    scratch.write("util/tests/ui/unknown.rs", unknown);
    scratch.write(
        "util/tests/pass/runs.rs",
        "fn main() {\n    assert_eq!(util::count(), 1);\n}\n",
    );
    age(&scratch.0);
    let trace = scratch.0.with_extension("trace.json");
    // The rustc processes of the last run, by their spans in its trace.
    let rustc = format!("\"name\":\"rustc{}\",\"cat\":\"process\"", std::env::consts::EXE_SUFFIX);
    let compiles = || fs::read_to_string(&trace).unwrap().matches(&rustc).count();
    // The exit code, the standard error, and the rustc processes of a run.
    let test = |args: &[&str]| {
        let output = scratch.sr(&[&["--trace", trace.to_str().unwrap(), "test", "-F", "full"], args].concat());
        let stderr = String::from_utf8(output.stderr).unwrap();
        (output.status.code(), stderr, compiles())
    };
    let diagnostics = "error[E0425]: cannot find function `missing` in crate `util`\n --> tests/ui/unknown.rs:2:11\n  |\n\
                       2 |     util::missing();\n  |           ^^^^^^^ not found in `util`\n";
    // Without `full`, the cases of the set are one SR5033 line.
    let output = scratch.sr(&["test"]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    let skipped = "warning[SR5033]: the 3 cases of the ui crate `ui` of `util` did not build or run\n";
    assert_eq!(
        (
            output.status.code(),
            stderr.matches("SR5033").count(),
            stderr.contains(skipped)
        ),
        (Some(0), 1, true),
        "{stderr}"
    );
    let (code, stderr, _) = test(&[]);
    let missing = format!(
        "Output of `tests/ui/unknown.rs` of the ui crate `ui` of `util`:\nNo file `tests/ui/unknown.stderr` holds the \
         expected diagnostics. `sr test --bless` writes these:\n{diagnostics}error[SR5052]: `tests/ui/unknown.rs` of the \
         ui crate `ui` of `util` fails: `tests/ui/unknown.stderr` is missing\n  \
         = help: run `sr test --bless` to write the file, when the diagnostics are right\n\
         error[SR5077]: `tests/ui/unknown.rs` of the ui crate `ui` of `util` failed\n  \
         = help: run it again with `sr test -p util --features full crate:ui`\n\
         Run `sr explain SR5077` for the explanation.\n"
    );
    assert_eq!(
        (code, stderr.ends_with(&missing), stderr.contains("E0308")),
        (Some(1), true, false),
        "{stderr}"
    );
    // The failed case has the status SR5052, and its run recorded its outcome, so `--failed` compares it alone.
    let output = scratch.sr(&["--format", "json", "test", "-F", "full", "--failed"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut outcomes: Vec<String> = (records(&stdout, "case").into_iter().map(Json::parse))
        .filter(|case| case.get("package").text() == "util")
        .map(|case| format!("{} {}", case.get("name").text(), case.get("outcome").text()))
        .collect();
    outcomes.sort();
    let mut statuses: Vec<String> = (records(&stdout, "test").into_iter().map(Json::parse))
        .filter(|test| test.get("harness").text() == "ui")
        .map(|test| test.get("status").text().to_owned())
        .collect();
    statuses.sort();
    let filtered = [
        "tests/pass/runs.rs filtered",
        "tests/ui/typed.rs filtered",
        "tests/ui/unknown.rs failed",
    ];
    assert_eq!(
        (output.status.code(), outcomes, statuses),
        (
            Some(1),
            filtered.map(str::to_owned).to_vec(),
            vec!["SR5052".to_owned(), "exit 0".to_owned()]
        ),
        "{stdout}"
    );
    // The bless takes the results of the first run, so it compiles nothing.
    let (code, stderr, spans) = test(&["--bless"]);
    let wrote = stderr.contains("Wrote `util/tests/ui/unknown.stderr`\n");
    let passed = stderr
        .lines()
        .any(|line| line.starts_with("test         passed ") && line.contains("3 tests passed"));
    assert_eq!((code, wrote, passed, spans), (Some(0), true, true, 0), "{stderr}");
    let blessed = fs::read_to_string(scratch.0.join("util/tests/ui/unknown.stderr")).unwrap();
    assert_eq!(blessed, diagnostics);
    // A second run takes each result of the store, and a pass case runs.
    let output = scratch.sr(&[
        "--trace",
        trace.to_str().unwrap(),
        "--format",
        "json",
        "test",
        "-F",
        "full",
    ]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut cases: Vec<String> = (records(&stdout, "case").into_iter().map(Json::parse))
        .filter(|case| case.get("package").text() == "util")
        .map(|case| {
            ["crate", "kind", "name", "outcome"]
                .map(|key| case.get(key).text())
                .join(" ")
        })
        .collect();
    cases.sort();
    let harnesses: Vec<String> = (records(&stdout, "test").into_iter().map(Json::parse))
        .filter(|test| test.get("kind").text() == "ui")
        .map(|test| test.get("harness").text().to_owned())
        .collect();
    assert_eq!(
        (output.status.code(), cases, harnesses, compiles()),
        (
            Some(0),
            vec![
                "ui test tests/pass/runs.rs passed".to_owned(),
                "ui ui tests/ui/typed.rs passed".to_owned(),
                "ui ui tests/ui/unknown.rs passed".to_owned(),
            ],
            vec!["ui".to_owned(), "ui".to_owned()],
            0
        ),
        "{stdout}"
    );
    // A run reads each expected file again, so a changed message fails with no compile.
    scratch.write("util/tests/ui/typed.stderr", &typed.replace("due to", "because of"));
    let (code, stderr, spans) = test(&[]);
    let diff = "Output of `tests/ui/typed.rs` of the ui crate `ui` of `util`:\n`tests/ui/typed.stderr` differs from \
                the diagnostics (`-` the file, `+` the diagnostics):\n error[E0308]: mismatched types\n  \
                --> tests/ui/typed.rs:2:17\n   |\n \
                2 |     let _: () = (util::count(), helper::help());\n   \
                |            --   ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ expected `()`, found `(u32, u8)`\n   |            |\n\
                -  |            expected because of this\n+  |            expected due to this\n   |\n   \
                = note: expected unit type `()`\n                  found tuple `(u32, u8)`\nerror[SR5052]: \
                `tests/ui/typed.rs` of the ui crate `ui` of `util` fails: its diagnostics differ from \
                `tests/ui/typed.stderr`\n";
    assert_eq!((code, stderr.contains(diff), spans), (Some(1), true, 0), "{stderr}");
    // `--bless` replaces a file that differs.
    let (code, stderr, _) = test(&["--bless"]);
    let typed_now = fs::read_to_string(scratch.0.join("util/tests/ui/typed.stderr")).unwrap();
    assert_eq!((code, typed_now.as_str()), (Some(0), typed), "{stderr}");
    scratch.write("util/tests/ui/unknown.rs", "fn main() {\n    util::greet();\n}\n");
    age(&scratch.0.join("util/tests/ui/unknown.rs"));
    let (code, stderr, spans) = test(&[]);
    let compiled = "Output of `tests/ui/unknown.rs` of the ui crate `ui` of `util`:\nThe case compiled, but a \
                    compile-fail case must not compile.\nerror[SR5052]: `tests/ui/unknown.rs` of the ui crate `ui` of \
                    `util` fails: it compiled\nerror[SR5077]: `tests/ui/unknown.rs` of the ui crate `ui` of `util` failed\n  \
                    = help: run it again with `sr test -p util --features full crate:ui`\n\
                    ";
    assert_eq!((code, stderr.contains(compiled), spans), (Some(1), true, 1), "{stderr}");
    // A panic of a constant names the module of its crate.
    let named = "fn main() {}\n\nconst _: () = panic!(\"{}\", module_path!());\n";
    scratch.write("util/tests/ui/unknown.rs", named);
    age(&scratch.0.join("util/tests/ui/unknown.rs"));
    let (code, stderr, _) = test(&["--bless"]);
    let crate_named = "error[E0080]: evaluation panicked: $CRATE\n --> tests/ui/unknown.rs:3:15\n  |\n\
                       3 | const _: () = panic!(\"{}\", module_path!());\n  |               \
                       ^^^^^^^^^^^^^^^^^^^^^^^^^^^^ evaluation of `_` failed here\n";
    let blessed = fs::read_to_string(scratch.0.join("util/tests/ui/unknown.stderr")).unwrap();
    assert_eq!((code, blessed.as_str()), (Some(0), crate_named), "{stderr}");
    // The error of a constant shows only when the case builds: a check of it compiles.
    let monomorphized = "struct Foo<T>(T);\n\nimpl<T> Foo<T> {\n    const BAR: () = panic!();\n}\n\n\
                         fn f<T>() {\n    let () = Foo::<T>::BAR;\n}\n\nfn main() {\n    f::<u8>();\n}\n";
    scratch.write("util/tests/ui/unknown.rs", monomorphized);
    age(&scratch.0.join("util/tests/ui/unknown.rs"));
    let (code, stderr, spans) = test(&[]);
    let differs = "Output of `tests/ui/unknown.rs` of the ui crate `ui` of `util`:\n`tests/ui/unknown.stderr` differs \
                   from the diagnostics";
    assert_eq!(
        (
            code,
            stderr.contains(differs),
            stderr.contains("\n+error[E0080]: evaluation panicked: explicit panic\n"),
            spans
        ),
        (Some(1), true, true, 1),
        "{stderr}"
    );
    // rustc writes no dep-info when it stops at a parse error, and the case keeps its result.
    scratch.write("util/tests/ui/unknown.rs", "fn main() {\n");
    age(&scratch.0.join("util/tests/ui/unknown.rs"));
    let (code, stderr, _) = test(&["--bless"]);
    let unclosed = "error: this file contains an unclosed delimiter\n --> tests/ui/unknown.rs:1:13\n  |\n1 | fn main() {\n  \
                    |           -^\n  |           |\n  |           unclosed delimiter\n";
    let blessed = fs::read_to_string(scratch.0.join("util/tests/ui/unknown.stderr")).unwrap();
    assert_eq!((code, blessed.as_str()), (Some(0), unclosed), "{stderr}");
    // `--bless` writes no expected file that is a link: the write would replace the link with a file.
    #[cfg(unix)]
    {
        let outside = scratch.0.parent().unwrap().join("outside.stderr");
        fs::write(&outside, "").unwrap();
        let expected = scratch.0.join("util/tests/ui/unknown.stderr");
        fs::remove_file(&expected).unwrap();
        std::os::unix::fs::symlink(&outside, &expected).unwrap();
        let (code, stderr, _) = test(&["--bless"]);
        let refused = "error[SR1025]: the write of `util/tests/ui/unknown.stderr` names no file of the workspace: \
                       `util/tests/ui/unknown.stderr` is a link\n";
        let linked = fs::symlink_metadata(&expected).unwrap().is_symlink();
        assert_eq!(
            (code, stderr.contains(refused), linked, fs::read(&outside).unwrap()),
            (Some(1), true, true, Vec::new()),
            "{stderr}"
        );
    }
}

/// Contract: a case of a `ui` crate exists in a context where the
/// `when` of its set and of its pattern hold, on the features of the request, with `miri` false. A set whose `ignore`
/// holds, here `rustversion = "nightly"` on the nightly toolchain of the tests, compiles nothing, and its cases are one
/// SR5046 line. A case builds where a pass case of its set exists, and checks where none does, as trybuild checks a
/// project with no pass case: so a constant that fails after monomorphization compiles with `-F a` and fails with `-F
/// b`. Catches a `when` of `any` that a feature does not reach, a case under `not(miri)` that does not exist, an
/// ignored case that compiles, a set that builds for a pass case that does not exist here, and one that checks for a
/// pass case that does. Oracle: trybuild 1.0.122 (`src/cargo.rs`, `build` with a pass case, else
/// `check`), by hand.
#[test]
fn a_case_of_a_ui_crate_exists_where_its_conditions_hold() {
    let scratch = Scratch::new("test-ui-when");
    let manifest = "[package]\nname = \"util\"\n\n[features]\na = []\nb = []\n\n[crates.ui]\nkind = \"ui\"\n\
                    fail = [{ path = \"tests/ui/late.rs\", when = 'cfg(any(feature = \"a\", feature = \"b\"))' }, \
                    { path = \"tests/ui/early.rs\", when = \"cfg(not(miri))\" }]\n\
                    pass = [{ path = \"tests/pass/ok.rs\", when = 'cfg(feature = \"b\")' }]\n\n\
                    [crates.nightly]\nkind = \"ui\"\nfail = [\"tests/nightly/*.rs\"]\n\
                    ignore = 'cfg(rustversion = \"nightly\")'\n";
    scratch.write("util/subrosa.toml", manifest);
    let late = "struct Foo<T>(T);\n\nimpl<T> Foo<T> {\n    const BAR: () = panic!();\n}\n\n\
                fn f<T>() {\n    let () = Foo::<T>::BAR;\n}\n\nfn main() {\n    f::<u8>();\n}\n";
    scratch.write("util/tests/ui/late.rs", late);
    scratch.write("util/tests/ui/early.rs", "fn main() {\n    let _: () = 1;\n}\n");
    scratch.write("util/tests/pass/ok.rs", "fn main() {}\n");
    scratch.write("util/tests/nightly/x.rs", "fn main() {\n    let _: () = 1;\n}\n");
    let test = |features: &[&str]| {
        let output = scratch.sr(&[&["test", "-p", "util", "--no-capture"], features].concat());
        String::from_utf8(output.stderr).unwrap()
    };
    // Each case that ran: the early case, the late case, the pass case, and the case of `nightly`.
    let ran = |stderr: &str| {
        [
            "util::ui/ui tests/ui/early.rs",
            "tests/ui/late.rs",
            "tests/pass/ok.rs",
            "tests/nightly/x.rs",
        ]
        .map(|case| stderr.contains(case))
    };
    let ignored = "warning[SR5046]: the case of the ui crate `nightly` of `util` did not build or run\n  \
                   = note: its `ignore` holds here: `cfg(rustversion = \"nightly\")`\n";
    let stderr = test(&[]);
    assert_eq!(
        (ran(&stderr), stderr.contains(ignored)),
        ([true, false, false, false], true),
        "{stderr}"
    );
    let output = "Output of `tests/ui/late.rs` of the ui crate `ui` of `util`:\n";
    let stderr = test(&["-F", "a"]);
    let compiled = format!("{output}The case compiled, but a compile-fail case must not compile.\n");
    assert_eq!(
        (ran(&stderr), stderr.contains(&compiled)),
        ([true, true, false, false], true),
        "{stderr}"
    );
    let stderr = test(&["-F", "b"]);
    let built = format!(
        "{output}No file `tests/ui/late.stderr` holds the expected diagnostics. `sr test --bless` writes these:\n\
         error[E0080]: evaluation panicked: explicit panic\n"
    );
    assert_eq!(
        (ran(&stderr), stderr.contains(&built)),
        ([true, true, true, false], true),
        "{stderr}"
    );
}

/// Writes the stand-in of trybuild that the fixtures of `replaces` link: each call panics, so a run of a replaced test
/// fails.
fn trybuild_stand_in(scratch: &Scratch) {
    scratch.write(
        "trybuild/Cargo.toml",
        "[package]\nname = \"trybuild\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    let trybuild = "pub struct TestCases;\n\nimpl TestCases {\n    pub fn new() -> Self {\n        Self\n    }\n\n    \
                    pub fn pass(&self, _: &str) {\n        panic!(\"trybuild runs\");\n    }\n\n    \
                    pub fn compile_fail(&self, _: &str) {\n        panic!(\"trybuild runs\");\n    }\n}\n";
    scratch.write("trybuild/src/lib.rs", trybuild);
}

/// The exit code of `sr --format json <args>` in `scratch`, each case record as `<crate> <name> <outcome>`, sorted, the
/// crate of each action that started, and each diagnostic record.
fn replacing(scratch: &Scratch, args: &[&str]) -> (Option<i32>, Vec<String>, Vec<String>, Vec<String>) {
    let output = scratch.sr(&[&["--format", "json"], args].concat());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut cases: Vec<String> = (records(&stdout, "case").into_iter().map(Json::parse))
        .map(|case| {
            ["crate", "name", "outcome"]
                .map(|key| case.get(key).text().to_owned())
                .join(" ")
        })
        .collect();
    cases.sort();
    let diagnostics: Vec<String> = records(&stdout, "diagnostic").into_iter().map(str::to_owned).collect();
    (output.status.code(), cases, compiled(&stdout), diagnostics)
}

/// Contract: a `ui` crate runs in place of the test of libtest that it replaces. `sr test`
/// runs each other test of the crate and the cases of the `ui` crate, and the replaced test, in a module that the root
/// file holds inline, is `filtered`. A test of an attribute that the reader does not know, such as
/// `#[cfg_attr(not(miri), test)]`, runs. A crate whose each test a `ui` crate replaces does not build under `sr test`,
/// and `sr build --kind test` builds it. A word that takes the replaced test takes the cases of the `ui` crate. A
/// replaced test that failed before `replaces` is no test of `--failed`. A call that an edit adds to a replaced test fails `sr test` with
/// SR1034, which names the call, and nothing builds. Catches a replaced test that runs, a filter that takes another
/// test, a test in an inline module that the check does not find, a crate that counts as replaced whole while it holds
/// another test, a crate of replaced tests that builds under `sr test` or not under `sr build`, a word of a replaced test
/// that selects no test (SR5047), a replaced test that `--failed` selects, and a check that
/// misses a call. Oracle: the rules above, and the fixture: its `trybuild` panics in each call, so each run
/// of a replaced test fails.
#[test]
fn a_ui_crate_runs_in_place_of_the_test_that_it_replaces() {
    let scratch = Scratch::new("test-ui-replaces");
    let manifest = "[package]\nname = \"util\"\ntest-layout = \"cargo\"\n\n[test-deps]\ntrybuild = { path = \"../trybuild\" }\n\n\
                    [crates.compiletests-ui]\nkind = \"ui\"\npass = [\"tests/pass/*.rs\"]\n\
                    replaces = { crate = \"compiletests\", test = \"tests::compile_test\" }\n\n\
                    [crates.uitests-ui]\nkind = \"ui\"\npass = [\"tests/run/*.rs\"]\nreplaces = { crate = \"uitests\", test = \"ui\" }\n\n\
                    [crates.macrotests-ui]\nkind = \"ui\"\npass = [\"tests/macro/*.rs\"]\n\
                    replaces = { crate = \"macrotests\", test = \"ui\" }\n";
    let unreplaced = manifest.replace(
        "replaces = { crate = \"compiletests\", test = \"tests::compile_test\" }\n",
        "",
    );
    scratch.write("util/subrosa.toml", &unreplaced);
    trybuild_stand_in(&scratch);
    let compiletests = |calls: &str| {
        format!(
            "#[test]\nfn other() {{}}\n\nmod tests {{\n    #[test]\n    fn compile_test() {{\n        \
             let t = trybuild::TestCases::new();\n        t.pass(\"tests/pass/*.rs\");\n{calls}    }}\n}}\n"
        )
    };
    scratch.write("util/tests/compiletests.rs", &compiletests(""));
    let ui = |pattern: &str| {
        format!("#[test]\nfn ui() {{\n    let t = trybuild::TestCases::new();\n    t.pass(\"{pattern}\");\n}}\n")
    };
    scratch.write("util/tests/uitests.rs", &ui("tests/run/*.rs"));
    let macrotests = format!(
        "{}\n#[cfg_attr(not(miri), test)]\nfn runs() {{}}\n",
        ui("tests/macro/*.rs")
    );
    scratch.write("util/tests/macrotests.rs", &macrotests);
    for case in ["pass/a.rs", "run/b.rs", "macro/c.rs"] {
        scratch.write(&format!("util/tests/{case}"), "fn main() {}\n");
    }
    // A run before `replaces` records that the trybuild test failed.
    let (code, cases, _, _) = replacing(&scratch, &["test", "-p", "util"]);
    let failed = "compiletests tests::compile_test failed".to_owned();
    assert_eq!((code, cases.contains(&failed)), (Some(1), true), "{cases:?}");
    scratch.write("util/subrosa.toml", manifest);
    // A replaced test keeps no outcome, so `--failed` does not select it, and each case is `filtered`.
    let (code, cases, _, diagnostics) = replacing(&scratch, &["test", "-p", "util", "--failed"]);
    let filtered = [
        "compiletests other filtered",
        "compiletests tests::compile_test filtered",
        "compiletests-ui tests/pass/a.rs filtered",
        "macrotests runs filtered",
        "macrotests ui filtered",
        "macrotests-ui tests/macro/c.rs filtered",
        "uitests-ui tests/run/b.rs filtered",
    ];
    assert_eq!(
        (code, cases),
        (Some(0), filtered.map(str::to_owned).to_vec()),
        "{diagnostics:?}"
    );
    let (code, cases, started, diagnostics) = replacing(&scratch, &["test", "-p", "util"]);
    let expected = [
        "compiletests other passed",
        "compiletests tests::compile_test filtered",
        "compiletests-ui tests/pass/a.rs passed",
        "macrotests runs passed",
        "macrotests ui filtered",
        "macrotests-ui tests/macro/c.rs passed",
        "uitests-ui tests/run/b.rs passed",
    ];
    assert_eq!(
        (code, cases),
        (Some(0), expected.map(str::to_owned).to_vec()),
        "{diagnostics:?}"
    );
    let built = |started: &[String], krate: &str| started.iter().any(|started| started == krate);
    let crates = ["compiletests", "macrotests", "uitests"];
    assert_eq!(
        crates.map(|krate| built(&started, krate)),
        [true, true, false],
        "{started:?}"
    );
    let (code, cases, _, diagnostics) = replacing(&scratch, &["test", "-p", "util", "compile_test"]);
    let expected = [
        "compiletests other filtered",
        "compiletests tests::compile_test filtered",
        "compiletests-ui tests/pass/a.rs passed",
        "macrotests runs filtered",
        "macrotests ui filtered",
    ];
    assert_eq!(
        (code, cases),
        (Some(0), expected.map(str::to_owned).to_vec()),
        "{diagnostics:?}"
    );
    let (code, _, started, _) = replacing(&scratch, &["build", "--kind", "test", "-p", "util"]);
    assert_eq!((code, built(&started, "uitests")), (Some(0), true), "{started:?}");
    scratch.write(
        "util/tests/compiletests.rs",
        &compiletests("        t.compile_fail(\"tests/pass/*.rs\");\n"),
    );
    let uncovered = r#"{"type":"diagnostic","severity":"error","code":"SR1034","message":"crate `compiletests-ui` of kind `ui` cannot replace the test `tests::compile_test` of crate `compiletests`","source":null,"labels":[],"notes":["util/tests/compiletests.rs:9: the call `compile_fail(\"tests/pass/*.rs\")` has no entry in `fail`"],"help":["change crate `compiletests-ui` to match the test, run `sr import` again, or remove `replaces` so that `sr test` runs the test"]}"#;
    assert_eq!(
        replacing(&scratch, &["test", "-p", "util"]),
        (Some(1), Vec::new(), Vec::new(), vec![uncovered.to_owned()])
    );
}

/// Contract: a replaced test is a test of the one crate of its name whose root file holds
/// it. A test of that name in another crate of the name runs, also below a module of another file. When two crates of
/// the name hold a test of that name, `replaces` cannot name one, and SR1035 names both files. Each test of the name
/// must convert to the set, also a second one under another condition. A name that no file holds is SR1034. A root that
/// does not read gives the error of its compile, and no SR1034. Catches a filter that takes each crate of the name, a
/// check that compares only the first test of a name, and a false SR1034 for an open delimiter. Oracle: the rules
/// above, and the fixture, by hand: the library and the binary of `app` share the name `app`, and its
/// `trybuild` panics in each call. The library also holds `tests::beside`, which runs.
#[test]
fn a_replaced_test_is_a_test_of_the_one_crate_whose_root_holds_it() {
    let scratch = Scratch::new("test-ui-holders");
    trybuild_stand_in(&scratch);
    let manifest = |test: &str| {
        format!(
            "[package]\nname = \"app\"\n\n[deps]\nutil = true\n\n[test-deps]\ntrybuild = {{ path = \"../trybuild\" }}\n\n\
             [crates.app-ui]\nkind = \"ui\"\npass = [\"tests/pass/*.rs\"]\nwhen = \"cfg(test)\"\n\
             replaces = {{ crate = \"app\", test = \"{test}\" }}\n"
        )
    };
    scratch.write("app/subrosa.toml", &manifest("tests::ui"));
    let ui = |condition: &str| {
        format!(
            "    {condition}#[test]\n    fn ui() {{\n        let t = trybuild::TestCases::new();\n        \
             t.pass(\"tests/pass/*.rs\");\n    }}\n"
        )
    };
    let library = |tests: &str| format!("#[cfg(test)]\nmod tests {{\n{tests}}}\n");
    scratch.write(
        "app/src/lib.rs",
        &library(&format!("{}\n    #[test]\n    fn beside() {{}}\n", ui(""))),
    );
    let main = "fn main() {\n    println!(\"{}\", util::greet());\n}\n";
    scratch.write("app/src/main.rs", &format!("mod tests;\n\n{main}"));
    scratch.write("app/src/tests.rs", "#[test]\nfn ui() {}\n");
    scratch.write("app/tests/pass/a.rs", "fn main() {}\n");
    let test = || replacing(&scratch, &["test", "-p", "app"]);
    let (code, cases, _, diagnostics) = test();
    // The library and the binary each hold `tests::ui`, and only that of the library is replaced.
    let expected = [
        "app tests::beside passed",
        "app tests::ui filtered",
        "app tests::ui passed",
        "app-ui tests/pass/a.rs passed",
    ];
    assert_eq!(
        (code, cases),
        (Some(0), expected.map(str::to_owned).to_vec()),
        "{diagnostics:?}"
    );
    // The code and the notes of each diagnostic of a run that fails.
    let failed = |run: (Option<i32>, Vec<String>, Vec<String>, Vec<String>)| {
        let diagnostics = run.3.iter().map(|text| Json::parse(text));
        let diagnostics = diagnostics.map(|diagnostic| {
            (
                diagnostic.get("code").text().to_owned(),
                diagnostic.get("notes").texts().join("\n"),
            )
        });
        (run.0, diagnostics.collect::<Vec<_>>())
    };
    scratch.write(
        "app/src/main.rs",
        &format!("mod tests {{\n    #[test]\n    fn ui() {{}}\n}}\n\n{main}"),
    );
    let both = "`app/src/lib.rs` and `app/src/main.rs` each hold a test of that name";
    assert_eq!(failed(test()), (Some(1), vec![("SR1035".to_owned(), both.to_owned())]));
    scratch.write("app/src/main.rs", main);
    scratch.write("app/subrosa.toml", &manifest("tests::other"));
    let none = "no `#[test] fn` of that name is at the top level of `app/src/lib.rs` or `app/src/main.rs` or in a module \
                that the file holds inline";
    assert_eq!(failed(test()), (Some(1), vec![("SR1034".to_owned(), none.to_owned())]));
    scratch.write(
        "app/subrosa.toml",
        &manifest("tests::ui").replace("cfg(test)", "cfg(all(test, unix))"),
    );
    scratch.write(
        "app/src/lib.rs",
        &library(&format!(
            "{}\n{}",
            ui("#[cfg(unix)]\n    "),
            ui("#[cfg(not(unix))]\n    ")
        )),
    );
    let second =
        "the test gives `when = \"cfg(all(test, not(unix)))\"`, and the set gives `when = \"cfg(all(test, unix))\"`";
    assert_eq!(
        failed(test()),
        (Some(1), vec![("SR1034".to_owned(), second.to_owned())])
    );
    scratch.write("app/src/lib.rs", "#[cfg(test)]\nmod tests {\n");
    let (code, _, _, diagnostics) = test();
    assert_eq!(
        (code, diagnostics.iter().any(|text| text.contains("SR1034"))),
        (Some(1), false),
        "{diagnostics:?}"
    );
    assert!(
        diagnostics.iter().any(|text| text.contains("unclosed delimiter")),
        "{diagnostics:?}"
    );
}

/// Contract: each term that takes a replaced test also takes each case of its `ui` crate, and `!` before such a term
/// keeps each case out. A case keeps its own identity too: its `ui` crate and the kind `ui`. So `kind:test` also takes
/// the cases that replace a test of a `test` crate. The words give SR5033 for a `ui` crate that they take only through
/// its replaced test. Catches a selector that takes a case through its replaced test only as a whole: then `!kind:ui`,
/// `!compile_test`, and a `!test:` of one case let cases run, and `kind:ui compile_test` gives SR5047. Also catches a
/// case that `crate:` of its `ui` crate does not take, and a SR5033 line that such words drop. Oracle: the rules above,
/// by hand for the fixture. The test crate `c` holds `other` and `tests::compile_test`, which `c-ui` replaces with the
/// cases `a.rs` and `b.rs`. `tests::gated` needs the feature `full`, and `c-gated` replaces it.
#[test]
fn a_term_takes_each_case_of_the_ui_crate_of_a_test_that_it_takes() {
    let scratch = Scratch::new("test-ui-terms");
    trybuild_stand_in(&scratch);
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\ntest-layout = \"cargo\"\n\n[features]\nfull = []\n\n\
         [test-deps]\ntrybuild = { path = \"../trybuild\" }\n\n[crates.c-ui]\nkind = \"ui\"\npass = [\"tests/pass/*.rs\"]\n\
         replaces = { crate = \"c\", test = \"tests::compile_test\" }\n\n[crates.c-gated]\nkind = \"ui\"\n\
         pass = [\"tests/gated/*.rs\"]\nrequires = [\"full\"]\nreplaces = { crate = \"c\", test = \"tests::gated\" }\n",
    );
    let test = |gate: &str, name: &str, pattern: &str| {
        format!(
            "    {gate}#[test]\n    fn {name}() {{\n        let t = trybuild::TestCases::new();\n        \
             t.pass(\"{pattern}\");\n    }}\n"
        )
    };
    let tests = format!(
        "#[test]\nfn other() {{}}\n\nmod tests {{\n{}\n{}}}\n",
        test("", "compile_test", "tests/pass/*.rs"),
        test("#[cfg(feature = \"full\")]\n    ", "gated", "tests/gated/*.rs")
    );
    scratch.write("util/tests/c.rs", &tests);
    for case in ["pass/a.rs", "pass/b.rs", "gated/g.rs"] {
        scratch.write(&format!("util/tests/{case}"), "fn main() {}\n");
    }
    // The exit code, each case record, and whether a SR5033 line names `c-gated`.
    let test = |words: &[&str]| {
        let (code, cases, _, diagnostics) = replacing(&scratch, &[&["test", "-p", "util"], words].concat());
        let gated = |text: &String| text.contains("\"code\":\"SR5033\"") && text.contains("`c-gated`");
        (code, cases, diagnostics.iter().any(gated))
    };
    let run = |cases: &[&str]| cases.iter().map(|case| (*case).to_owned()).collect::<Vec<_>>();
    let (a, b) = ("c-ui tests/pass/a.rs passed", "c-ui tests/pass/b.rs passed");
    let (other, replaced) = ("c other passed", "c tests::compile_test filtered");
    // The plan knows no name of a case that waits, so a word of a name keeps the SR5033 line of each `ui` crate.
    let cases = |words: &[&str]| {
        let (code, cases, _) = test(words);
        (code, cases)
    };
    assert_eq!(test(&["!kind:ui"]), (Some(0), run(&[other, replaced]), false));
    assert_eq!(
        cases(&["compile_test", "!test:tests/pass/b.rs"]),
        (Some(0), run(&["c other filtered", replaced, a]))
    );
    assert_eq!(cases(&["!compile_test"]), (Some(0), run(&[other, replaced])));
    assert_eq!(cases(&["kind:ui", "compile_test"]), (Some(0), run(&[a, b])));
    assert_eq!(test(&["crate:c-ui"]), (Some(0), run(&[a, b]), false));
    assert_eq!(test(&["crate:c"]), (Some(0), run(&[other, replaced, a, b]), true));
    assert_eq!(cases(&["!kind:test"]), (Some(1), Vec::new()));
}

/// Contract: a group of `[test]` takes a case by
/// each identity that the words take it by, so a group whose selector takes a replaced test takes each case of the
/// `ui` crate that replaces it. Catches a group that takes a case only by its own crate and name: then the case of a
/// group that names the replaced test runs with no `timeout` (review of `0071376a`). Oracle: the rule, by hand: the
/// pass case runs for 30 s, and the group sets a `timeout` of 1 s, so the run stops with SR5024, which names the group.
#[test]
fn a_group_that_takes_a_replaced_test_takes_each_case_of_its_ui_crate() {
    let scratch = Scratch::new("test-ui-group");
    trybuild_stand_in(&scratch);
    let root = format!(
        "[workspace]\nmembers = [\"util\", \"app\"]\n\n[toolchain]\nchannel = \"{}\"\n\n\
         [test.groups.replaced]\ntests = [\"test:tests::compile_test\"]\ntimeout = 1\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\ntest-layout = \"cargo\"\n\n[test-deps]\ntrybuild = { path = \"../trybuild\" }\n\n\
         [crates.c-ui]\nkind = \"ui\"\npass = [\"tests/pass/*.rs\"]\n\
         replaces = { crate = \"c\", test = \"tests::compile_test\" }\n",
    );
    let tests = "mod tests {\n    #[test]\n    fn compile_test() {\n        let t = trybuild::TestCases::new();\n        \
                 t.pass(\"tests/pass/*.rs\");\n    }\n}\n";
    scratch.write("util/tests/c.rs", tests);
    let sleeps = "fn main() {\n    std::thread::sleep(std::time::Duration::from_secs(30));\n}\n";
    scratch.write("util/tests/pass/a.rs", sleeps);
    let (code, cases, _, diagnostics) = replacing(&scratch, &["test", "-p", "util"]);
    let stopped = |text: &&String| text.contains("\"code\":\"SR5024\"") && text.contains("[test.groups.replaced]");
    assert_eq!(
        (code, diagnostics.iter().filter(stopped).count()),
        (Some(1), 1),
        "{cases:?} {diagnostics:?}"
    );
}

/// Contract: a case of a `ui` crate builds as trybuild builds it, in the project of trybuild: `CARGO_MANIFEST_DIR`
/// names `target/tests/trybuild/<package>` of the root, which exists, and the package is `<package>-tests`. So a macro
/// reads a file from there, and the expected file names the directory as trybuild writes it. A pass case runs there.
/// rustc names the file of a case by its absolute path, as Cargo gives it to trybuild, also in a message, and a line of
/// source stays as written. A file in the `OUT_DIR` of the build script of a package takes the name
/// `$OUT_DIR[<package>]/<file>`, with no line number. Catches a case that sees the directory of its package, a macro
/// that reads a file below a directory that does not exist, and a pass case that runs elsewhere. Catches a quoted path
/// in a line of source that becomes absolute, and a file of the case in a message that does not. Catches a place of
/// `OUT_DIR` that is the output directory of the run, so that the name keeps the directories between them. Oracle:
/// trybuild 1.0.122 (`src/run.rs`, the project in `<target>/tests/trybuild/<crate>` and its package `<crate>-tests` of
/// version 0.0.0), by hand, and the file that trybuild 1.0.122 writes for `no_main.rs` under `cargo test`. For
/// `made.rs`: the rendering of rustc, and the form of a file of `OUT_DIR` in uniffi
/// `fixtures/uitests/tests/ui/interface_cannot_use_mut_self.stderr` at 2c73ed4a, by hand.
#[test]
fn a_case_of_a_ui_crate_builds_in_the_project_of_trybuild() {
    let scratch = Scratch::new("test-ui-project");
    let manifest = "[package]\nname = \"util\"\n\n[test-deps]\nhelper = { path = \"../helper\" }\n\n[crates.ui]\n\
                    kind = \"ui\"\nfail = [\"tests/ui/*.rs\"]\npass = [\"tests/pass/*.rs\"]\n";
    scratch.write("util/subrosa.toml", manifest);
    scratch.write(
        "helper/Cargo.toml",
        "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    scratch.write("helper/src/lib.rs", "");
    scratch.write("util/tests/data.txt", "data");
    let project = "const _: &str = include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../../../../util/tests/data.txt\"));\n\
                   const _: &[u8] = include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/Cargo.toml\"));\n\n\
                   fn main() {\n    compile_error!(concat!(env!(\"CARGO_PKG_NAME\"), \" \", env!(\"CARGO_MANIFEST_DIR\")));\n}\n";
    scratch.write("util/tests/ui/project.rs", project);
    scratch.write(
        "util/tests/ui/no_main.rs",
        "const _: &str = include_str!(\"src/x.rs\");\n",
    );
    scratch.write("util/tests/ui/src/x.rs", "");
    // A case that names a file of the `OUT_DIR` of the build script of its package.
    let script = "fn main() {\n    let out = std::env::var_os(\"OUT_DIR\").unwrap();\n    \
                  std::fs::write(std::path::Path::new(&out).join(\"made.rs\"), \"pub fn made(_: u8) {}\\n\").unwrap();\n}\n";
    scratch.write("util/build.rs", script);
    scratch.write(
        "util/src/lib.rs",
        "include!(concat!(env!(\"OUT_DIR\"), \"/made.rs\"));\n",
    );
    scratch.write("util/tests/ui/made.rs", "fn main() {\n    util::made();\n}\n");
    let pass =
        "fn main() {\n    assert!(std::env::current_dir().unwrap().ends_with(\"target/tests/trybuild/util\"));\n}\n";
    scratch.write("util/tests/pass/here.rs", pass);
    let output = scratch.sr(&["test", "-p", "util", "--bless", "--no-capture"]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    let blessed =
        |case: &str| fs::read_to_string(scratch.0.join(format!("util/tests/ui/{case}.stderr"))).unwrap_or_default();
    let expected = "error: util-tests $WORKSPACE/target/tests/trybuild/util\n --> tests/ui/project.rs:5:5\n  |\n\
                    5 |     compile_error!(concat!(env!(\"CARGO_PKG_NAME\"), \" \", env!(\"CARGO_MANIFEST_DIR\")));\n  |     \
                    ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^\n";
    let no_main = "error[E0601]: `main` function not found in crate `$CRATE`\n --> tests/ui/no_main.rs:1:42\n  |\n\
                   1 | const _: &str = include_str!(\"src/x.rs\");\n  |                                          \
                   ^ consider adding a `main` function to `$DIR/tests/ui/no_main.rs`\n";
    // rustc names the file by its place in the store. trybuild gives a file of another crate no line number.
    let made = "error[E0061]: this function takes 1 argument but 0 arguments were supplied\n --> tests/ui/made.rs:2:5\n  |\n\
                2 |     util::made();\n  |     ^^^^^^^^^^-- argument #1 of type `u8` is missing\n  |\n\
                note: function defined here\n --> $OUT_DIR[util]/made.rs\n  |\n  | pub fn made(_: u8) {}\n  \
                |        ^^^^\nhelp: provide the argument\n  |\n2 |     util::made(/* u8 */);\n  \
                |                ++++++++\n";
    let here = "   passed         util::test/ui tests/pass/here.rs\n";
    // The manifest of the project names each library of the case, each path as a placeholder and its directory.
    let mut dirs = Vec::new();
    let project = fs::read_to_string(scratch.0.join("target/tests/trybuild/util/Cargo.toml")).unwrap_or_default();
    let project: String = (project.split_inclusive('\n'))
        .map(|line| {
            match line
                .split_once("path = \"")
                .and_then(|(head, rest)| Some((head, rest.split_once('"')?)))
            {
                Some((head, (path, tail))) => {
                    dirs.push(fs::canonicalize(path.replace(r"\\", r"\")).unwrap());
                    format!("{head}path = <dir>{tail}")
                }
                None => line.to_owned(),
            }
        })
        .collect();
    let read = "[package]\nname = \"util-tests\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
                [dependencies]\nhelper = { package = \"helper\", path = <dir> }\nutil = { package = \"util\", path = <dir> }\n";
    let canonical = |dir: &str| fs::canonicalize(scratch.0.join(dir)).unwrap();
    assert_eq!(
        (
            output.status.code(),
            [blessed("project"), blessed("no_main"), blessed("made")],
            stderr.contains(here),
            project.as_str(),
            dirs
        ),
        (
            Some(0),
            [expected, no_main, made].map(str::to_owned),
            true,
            read,
            vec![canonical("helper"), canonical("util")]
        ),
        "{stderr}"
    );
}

/// Contract: a test binary that links trybuild, also through a library of the workspace, finds the features of its
/// package where trybuild 1.0.122 reads them, in the fingerprint of Cargo beside the directory of the binary. So a
/// trybuild test that the import keeps builds each case with the features of the request, as under `cargo test`, also
/// when the runner of its target starts it. Catches a test whose cases build with no feature, a test that calls
/// trybuild through a helper library and finds no file, and a file that goes beside the runner, not beside the binary.
/// Oracle: a library named `trybuild` that reads the file by the steps of `try_find_legacy_build_dir_layout` of
/// trybuild 1.0.122 (`src/features.rs`), and the features of each request, by hand.
#[test]
fn a_test_that_links_trybuild_finds_its_features_as_trybuild_reads_them() {
    let scratch = Scratch::new("test-trybuild-features");
    let root = format!(
        "[workspace]\nmembers = [\"util\", \"app\", \"wrap\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    // The runner starts the binary with each argument.
    let wrap = "fn main() {\n    let mut args = std::env::args_os().skip(1);\n    \
                let mut program = std::process::Command::new(args.next().unwrap());\n    \
                std::process::exit(program.args(args).status().unwrap().code().unwrap_or(1));\n}\n";
    scratch.write("wrap/src/main.rs", wrap);
    scratch.write(
        "wrap/subrosa.toml",
        "[package]\nname = \"wrap\"\n\n[crates.wrap]\nkind = \"bin\"\ntest = false\n",
    );
    let manifest = "[package]\nname = \"app\"\n\n[deps]\nutil = true\n\n[features]\nrt = []\n";
    scratch.write("app/subrosa.toml", manifest);
    scratch.write("app/src/lib.rs", "");
    // The test links trybuild through `util`, a helper library of the workspace.
    let helper = "[package]\nname = \"util\"\n\n[deps]\ntrybuild = { path = \"../trybuild\" }\n";
    scratch.write("util/subrosa.toml", helper);
    let library = "pub use trybuild::fingerprint;\n\npub fn greet() -> &'static str {\n    \"hi\"\n}\n";
    scratch.write("util/src/lib.rs", library);
    scratch.write(
        "trybuild/Cargo.toml",
        "[package]\nname = \"trybuild\"\nversion = \"1.0.122\"\nedition = \"2021\"\n",
    );
    // The steps of trybuild: the binary ends with `-<16 hex digits>`, and two directories up, `.fingerprint` holds one
    // directory that ends with that hash, which holds one JSON file.
    let lookup = "use std::{fs, path::PathBuf};\n\npub fn fingerprint() -> Option<String> {\n    \
                  let binary = PathBuf::from(std::env::args_os().next()?);\n    \
                  let name = binary.file_stem()?.to_str()?.to_owned();\n    \
                  let hash = name.get(name.len().checked_sub(17)?..)?.to_owned();\n    \
                  if !hash.starts_with('-') || !hash[1..].bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {\n        \
                  return None;\n    }\n    let up = binary.parent()?.parent()?.join(\".fingerprint\");\n    \
                  let dirs: Vec<PathBuf> = fs::read_dir(up).ok()?.flatten().map(|e| e.path())\n        \
                  .filter(|p| p.is_dir() && p.to_string_lossy().ends_with(&hash)).collect();\n    \
                  let [dir] = &dirs[..] else { return None };\n    \
                  let files: Vec<PathBuf> = fs::read_dir(dir).ok()?.flatten().map(|e| e.path())\n        \
                  .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == \"json\")).collect();\n    \
                  let [file] = &files[..] else { return None };\n    fs::read_to_string(file).ok()\n}\n";
    scratch.write("trybuild/src/lib.rs", lookup);
    let test = r##"#[test]
fn features() {
    let fingerprint = match cfg!(feature = "rt") {
        true => r#"{"features":"[\"rt\"]"}"#,
        false => r#"{"features":"[]"}"#,
    };
    assert_eq!(util::fingerprint().as_deref(), Some(fingerprint));
}
"##;
    scratch.write("app/tests/main.rs", test);
    assert_eq!(scratch.sr(&["build", "-p", "wrap"]).status.code(), Some(0));
    let program = format!("target/debug/wrap{}", std::env::consts::EXE_SUFFIX);
    let runner = format!("\n[target.\"cfg(all())\"]\nrunner = [\"{program}\"]\n");
    // The one test of each run ran and passed: it found the file with the features of its request. The runner starts
    // the first one, whose binary is new.
    for (entry, args) in [(runner.as_str(), &["test"][..]), ("", &["test", "-F", "rt"])] {
        scratch.write("subrosa.toml", &format!("{root}{entry}"));
        let output = scratch.sr(args);
        let stderr = String::from_utf8(output.stderr).unwrap();
        let passed = stderr.ends_with(" · 1 test passed\n");
        assert_eq!((output.status.code(), passed), (Some(0), true), "{args:?}: {stderr}");
    }
}

/// Contract: of the run units that are ready at once, each one whose last
/// recorded run failed a case starts first. The others follow by the microseconds of the longest own case of their
/// last recorded run, longest first. This holds for the runs after a warm build, and for the runs of a build whose
/// actions are store hits. Catches a run unit that weighs no recorded time, a failure that does not go first, and a
/// list that starts before the lane makes each run unit ready. Oracle: the `case` records of the run before give the
/// time of each case, and only `c` fails, by hand. Each run unit holds one case, which runs on the grant of its run.
/// With one token, the start events give the order. `b` sleeps and `c` fails, so plan order is not that order.
#[test]
fn sr_test_starts_failures_first_then_the_longest() {
    let scratch = Scratch::new("test-order");
    // Reuse is off: a run whose cases the store reuses starts no process, so its `case` records give no time.
    let root = format!(
        "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n\n[toolchain]\nchannel = \"{}\"\n\n[test]\nreuse = false\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    let slow = "std::thread::sleep(std::time::Duration::from_millis(300));";
    for (name, body) in [("a", ""), ("b", slow), ("c", "panic!(\"it fails\");")] {
        scratch.write(
            &format!("{name}/subrosa.toml"),
            &format!("[package]\nname = \"{name}\"\n"),
        );
        scratch.write(
            &format!("{name}/tests/main.rs"),
            &format!("#[test]\nfn case() {{\n    {body}\n}}\n"),
        );
    }
    // The crate of each run that started, in order, and the count of store hits. Then the crate of each run unit:
    // the failed one first, then by the time of its longest case.
    let test = |args: &[&str]| {
        let output = scratch.sr(&[&["--format", "json", "test", "--set", "jobs=1"], args].concat());
        let records: Vec<Json> = (String::from_utf8(output.stdout).unwrap().lines())
            .map(Json::parse)
            .collect();
        let events = |event: &'static str| (records.iter()).filter(move |record| record.get("event").text() == event);
        let started: Vec<String> = events("start")
            .map(|record| record.get("crate").text().to_owned())
            .collect();
        let hits = events("end").filter(|record| record.get("reason").text() == "reused");
        let mut longest = std::collections::BTreeMap::<&str, u64>::new();
        for record in records.iter().filter(|record| record.get("type").text() == "case") {
            let Json::Number(micros) = record.get("duration") else {
                panic!("{record:?}");
            };
            let case = longest.entry(record.get("crate").text()).or_default();
            *case = (*case).max(*micros);
        }
        let mut recorded: Vec<(bool, u64, String)> = (longest.into_iter())
            .map(|(krate, micros)| (krate == "c", micros, krate.to_owned()))
            .collect();
        recorded.sort_by_key(|&(failed, micros, _)| std::cmp::Reverse((failed, micros)));
        let order: Vec<String> = recorded.into_iter().map(|(.., krate)| krate).collect();
        ((started, hits.count()), order)
    };
    let (_, mut expected) = test(&[]);
    // A warm build runs no action, and ends the compile of each of the three packages as reused at its start. A request
    // that names each package keys the build again, with a store hit for each.
    let packages = ["--package", "a", "--package", "b", "--package", "c"];
    for (args, hits) in [(&[][..], 3), (&packages[..], 3)] {
        let (started, order) = test(args);
        assert_eq!(started, (expected, hits), "sr test {args:?}");
        expected = order;
    }
}

/// Contract: the own cases of a run start longest first, by the time of each case
/// in the history of its run unit. A case with no time starts after them, in the order of the list. Of the runs that
/// are ready at once, the run that holds the longest case starts first. Catches cases that start in the order of the
/// list, a case with no time that starts before a case with one, and runs that start by the time of the whole run.
/// The previous case records give the expected order. The start events identify the first ready binary.
/// Each case appends its name when it starts. With one job, the file gives the order within each binary.
/// The scheduler can admit cases from both binaries before either binary finishes.
#[test]
fn the_longest_case_starts_first_and_its_run_first() {
    let scratch = Scratch::new("test-longest");
    let root = format!(
        "[workspace]\nmembers = [\"util\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    let mut manifest =
        "[package]\nname = \"util\"\n\n[crates.util]\nkind = \"lib\"\ntest = false\ndoctest = false\n".to_owned();
    let case = "fn case(name: &str, millis: u64) {\n    use std::io::Write;\n    \
                let order = std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../order\");\n    \
                let mut file = std::fs::OpenOptions::new().create(true).append(true).open(order).unwrap();\n    \
                file.write_all(format!(\"{} {name}\\n\", env!(\"CARGO_CRATE_NAME\")).as_bytes()).unwrap();\n    \
                std::thread::sleep(std::time::Duration::from_millis(millis));\n}\n";
    // Each crate with its cases in the order of the list, and the sleep of each case.
    let fixture = [
        ("x", &[("a_short", 0), ("z_long", 800)][..]),
        ("y", &[("a", 0), ("b", 200), ("c", 400), ("d", 600)]),
    ];
    for (krate, cases) in fixture {
        let cases: String = (cases.iter())
            .map(|(name, millis)| format!("\n#[test]\nfn {name}() {{\n    case(\"{name}\", {millis});\n}}\n"))
            .collect();
        scratch.write(&format!("util/cases/{krate}.rs"), &format!("{case}{cases}"));
        writeln!(
            manifest,
            "\n[crates.{krate}]\nkind = \"test\"\npath = \"cases/{krate}.rs\""
        )
        .unwrap();
    }
    scratch.write("util/subrosa.toml", &manifest);
    let order = scratch.0.join("order");
    // Capture the run starts separately from the case starts that the fixture writes.
    let starts = |words: &[&str]| {
        let output = scratch.sr(&[&["--format", "json", "test", "--set", "jobs=1"], words].concat());
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(0), "{words:?}: {stderr}");
        let started = fs::read_to_string(&order).unwrap();
        fs::remove_file(&order).unwrap();
        let mut runs = Vec::new();
        let mut times = std::collections::BTreeMap::new();
        for record in String::from_utf8(output.stdout).unwrap().lines().map(Json::parse) {
            let krate = record.get("crate").text();
            if record.get("event").text() == "start" {
                runs.push(krate.to_owned());
            } else if record.get("type").text() == "case" && record.get("outcome").text() != "filtered" {
                let Json::Number(micros) = record.get("duration") else {
                    panic!("{record:?}");
                };
                times.insert(format!("{krate} {}", record.get("name").text()), *micros);
            }
        }
        (started, runs, times)
    };
    let mut times = starts(&["test:z_long", "test:b", "test:d"]).2;
    for _ in 0..2 {
        let (started, runs, ran) = starts(&[]);
        let mut ranked = fixture.map(|(krate, cases)| {
            let mut expected: Vec<_> = cases.iter().map(|&(name, _)| format!("{krate} {name}")).collect();
            expected.sort_by_key(|name| std::cmp::Reverse(times.get(name)));
            let observed: Vec<_> = started
                .lines()
                .filter(|line| line.split_once(' ').unwrap().0 == krate)
                .collect();
            assert_eq!(observed, expected);
            (times.get(&expected[0]), krate)
        });
        ranked.sort_by_key(|&(longest, _)| std::cmp::Reverse(longest));
        assert_eq!(runs, ranked.map(|(_, krate)| krate));
        times.extend(ran);
    }
}

/// Contract: `sr test --junit <file>` writes the JUnit report of each run, also when
/// a run failed, also into a directory that does not exist yet. Each run unit is a `testsuite`. A failed case has a `failure` with the status of its last process, then
/// the output of that process, or of its run when the run has one case, with no SGR sequence and with U+FFFD for each
/// control character that XML refuses. An ignored case is `skipped`, a flaky case passes with a `flakyFailure` that names
/// its attempt, and a filtered case is not there. Each name is escaped for XML. Catches a report that a failed run does
/// not write, a failure with no output or with the output of another case, raw SGR or NUL bytes in the XML, a flaky
/// case shown as a plain pass, a filtered case counted as run, and a name that breaks the XML. Oracle: the XML below,
/// written by hand from the fixture, at the path that `--junit` names: `fails` writes its two lines and exits with 3 on each run, after the line of
/// libtest that starts a run of one test. `custom` writes one line and exits with 1. `flaky` fails on its first run
/// alone, `ignored` is ignored, `--skip other` keeps `other` out, and the two doctests of `a&b.rs` pass. Only each `time`
/// varies, so the oracle compares it as `T`. A CI service splits tests by it. A case has the time of its own process, or
/// of its run when the run has one case. The two doctests share a process, so they have no time. In GitHub Actions, the
/// step summary gives the row of SR5077 for each failed case, and no row for the flaky case.
/// The expected text of `fails` is that of a harness with two threads, which needs two CPU slots. Its own machine
/// keeps both slots available.
#[test]
fn own_machine_a_junit_report_names_each_case_of_each_run() {
    let scratch = Scratch::new("junit");
    let root = format!(
        "[workspace]\nmembers = [\"app\"]\n\n[toolchain]\nchannel = \"{}\"\n\n[test]\nreuse = false\nretries = 1\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[crates.custom]\nkind = \"test\"\npath = \"tests/custom.rs\"\nharness = false\n",
    );
    scratch.write(
        "app/tests/custom.rs",
        "use std::io::Write;\n\nfn main() {\n    std::io::stdout().write_all(b\"a <b> & c\\n\").unwrap();\n    \
         std::process::exit(1);\n}\n",
    );
    // The package has no binary, so the test crate waits for no link of one.
    fs::remove_file(scratch.0.join("app/src/main.rs")).unwrap();
    let library = "#[path = \"a&b.rs\"]\npub mod ab;\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn passes() {}\n\n    \
                   #[test]\n    fn fails() {\n        use std::io::Write;\n        \
                   std::io::stdout().write_all(b\"out \\x1b[31mred\\x1b[0m\\n\").unwrap();\n        \
                   std::io::stderr().write_all(b\"err \\x00 nul\\n\").unwrap();\n        std::process::exit(3);\n    }\n\n    \
                   #[test]\n    #[ignore]\n    \
                   fn ignored() {}\n\n    #[test]\n    fn other() {}\n\n    #[test]\n    fn flaky() {\n        \
                   let path = std::env::var(\"RUNS\").unwrap();\n        \
                   let first = !std::path::Path::new(&path).exists();\n        std::fs::write(&path, \"\").unwrap();\n        \
                   assert!(!first, \"the first run fails\");\n    }\n}\n";
    scratch.write("app/src/lib.rs", library);
    scratch.write(
        "app/src/a&b.rs",
        "/// ```\n/// assert_eq!(1 + 1, 2);\n/// ```\npub fn f() {}\n\n/// ```\n/// assert_eq!(2 + 2, 4);\n/// ```\npub fn g() {}\n",
    );
    // `flaky` marks its first run in `target/`, which no build reads.
    let target = scratch.0.join("target");
    fs::create_dir_all(&target).unwrap();
    let summary = target.join("summary.md");
    // The report goes into a directory that does not exist, as the profile `ci` of Nextest writes it.
    let mut command = scratch.command(&["test", "--junit", "reports/ci/report.xml", "--", "--skip", "other"]);
    command
        .env("GITHUB_ACTIONS", "true")
        .env("GITHUB_STEP_SUMMARY", &summary);
    let output = command.env("RUNS", target.join("runs")).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = fs::read_to_string(scratch.0.join("reports/ci/report.xml")).unwrap();
    let mut pieces = report.split("time=\"");
    let mut timeless = pieces.next().unwrap().to_owned();
    for piece in pieces {
        let (_, rest) = piece.split_once('"').unwrap();
        timeless.push_str("time=\"T\"");
        timeless.push_str(rest);
    }
    // Cargo names a doctest by the path of its file from the root, with the separator of the host.
    let separator = std::path::MAIN_SEPARATOR;
    let expected = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                    <testsuites name=\"sr test\" tests=\"7\" failures=\"2\" errors=\"0\" skipped=\"1\" time=\"T\">\n  \
                    <testsuite name=\"app::lib/app\" tests=\"4\" failures=\"1\" errors=\"0\" skipped=\"1\" time=\"T\">\n    \
                    <testcase name=\"tests::fails\" classname=\"app::lib/app\" time=\"T\">\n      \
                    <failure message=\"exit 3\"/>\n      \
                    <system-out>\nrunning 1 test\nout red\n</system-out>\n      \
                    <system-err>err \u{FFFD} nul\n</system-err>\n    </testcase>\n    \
                    <testcase name=\"tests::flaky\" classname=\"app::lib/app\" time=\"T\">\n      \
                    <flakyFailure message=\"failed, then passed on attempt 2 of 2\"/>\n    </testcase>\n    \
                    <testcase name=\"tests::ignored\" classname=\"app::lib/app\" time=\"T\">\n      <skipped/>\n    </testcase>\n    \
                    <testcase name=\"tests::passes\" classname=\"app::lib/app\" time=\"T\"/>\n  </testsuite>\n  \
                    <testsuite name=\"app::doctest\" tests=\"2\" failures=\"0\" errors=\"0\" skipped=\"0\" time=\"T\">\n    \
                    <testcase name=\"app{separator}src{separator}a&amp;b.rs - ab::f (line 1)\" classname=\"app::doctest\"/>\n    \
                    <testcase name=\"app{separator}src{separator}a&amp;b.rs - ab::g (line 6)\" classname=\"app::doctest\"/>\n  </testsuite>\n  \
                    <testsuite name=\"app::test/custom\" tests=\"1\" failures=\"1\" errors=\"0\" skipped=\"0\" time=\"T\">\n    \
                    <testcase name=\"custom\" classname=\"app::test/custom\" time=\"T\">\n      \
                    <failure message=\"exit 1\"/>\n      \
                    <system-out>a &lt;b&gt; &amp; c\n</system-out>\n    </testcase>\n  </testsuite>\n\
                    </testsuites>\n"
    );
    assert_eq!(timeless, expected);
    // The step summary gives the row of SR5077 for each failed case, with its status, each cell escaped for Markdown.
    let failed = [
        "| error |  | error\\[SR5077\\]\\: \\`tests\\:\\:fails\\` of the library of \\`app\\` failed\\: exit 3 |",
        "| error |  | error\\[SR5077\\]\\: \\`custom\\` of the test \\`custom\\` of \\`app\\` failed\\: exit 1 |",
    ];
    let summary = fs::read_to_string(&summary).unwrap();
    let rows: Vec<&str> = summary.lines().filter(|line| line.contains("SR5077")).collect();
    assert_eq!(rows, failed, "{summary}");
}

/// Each case gets an empty directory, and that of a pass disappears on exit. Other Unix users have no access.
/// The name and slash take at most seven bytes of a Unix socket path under an explicit temporary root.
/// Both cases create `t-0`. Sharing the directory breaks the second create.
/// An empty `RUSTC_WRAPPER` overrides Cargo's configured wrapper. Otherwise a nested Cargo can leave
/// an sccache server using the directory after its removal.
#[test]
fn each_case_runs_with_a_private_temporary_directory() {
    let scratch = Scratch::new("private-temporary");
    let counted = "static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);\n\n\
                   fn counted() {\n    assert_eq!(std::env::var(\"RUSTC_WRAPPER\").as_deref(), Ok(\"\"));\n    \
                   let temporary = std::env::temp_dir();\n    \
                   #[cfg(unix)] {\n        use std::os::unix::fs::MetadataExt;\n        \
                   assert_eq!(temporary.metadata().unwrap().mode() & 0o077, 0);\n        \
                   assert!(temporary.file_name().unwrap().len() <= 6);\n    }\n    \
                   assert_eq!(std::fs::read_dir(&temporary).unwrap().count(), 0, \"a new directory is empty\");\n    \
                   let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);\n    \
                   std::fs::create_dir(temporary.join(format!(\"t-{next}\"))).unwrap();\n}\n\n\
                   #[test]\nfn first() {\n    counted();\n}\n\n#[test]\nfn second() {\n    counted();\n}\n";
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.counted]\nkind = \"test\"\npath = \"tests/counted.rs\"\n",
    );
    scratch.write("util/tests/counted.rs", counted);
    let temporary = scratch.0.parent().unwrap().join("temporary");
    fs::create_dir_all(&temporary).unwrap();
    let output = scratch
        .command(&["test", "crate:counted"])
        .env("TMPDIR", &temporary)
        .env("TMP", &temporary)
        .env("TEMP", &temporary)
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    let left: Vec<_> = fs::read_dir(&temporary)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, Vec::<std::ffi::OsString>::new());
}

/// SR5077 must name exactly the directories where failed cases and custom harnesses left files.
/// This catches deleted evidence and a stale path when the case removed its own directory.
/// The two retained files identify their writers.
#[test]
fn a_failed_test_leaves_its_files() {
    let scratch = Scratch::new("test-leaves");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.cases]\nkind = \"test\"\npath = \"tests/cases.rs\"\n\n\
         [crates.whole]\nkind = \"test\"\npath = \"tests/whole.rs\"\nharness = false\n",
    );
    let leave =
        "fn leave(text: &str) {\n    std::fs::write(std::env::temp_dir().join(\"left\"), text).unwrap();\n}\n\n";
    let cases = "#[test]\nfn empty() {\n    panic!();\n}\n\n#[test]\nfn fails() {\n    leave(\"case\");\n    panic!();\n}\n\n\
                 #[test]\nfn removed() {\n    std::fs::remove_dir(std::env::temp_dir()).unwrap();\n    panic!();\n}\n\n\
                 #[test]\nfn passes() {\n    leave(\"pass\");\n}\n";
    scratch.write("util/tests/cases.rs", &format!("{leave}{cases}"));
    let whole = "fn main() {\n    leave(\"whole\");\n    panic!();\n}\n";
    scratch.write("util/tests/whole.rs", &format!("{leave}{whole}"));
    let temporary = scratch.0.parent().unwrap().join("temporary");
    fs::create_dir_all(&temporary).unwrap();
    let output = (scratch.command(&["test", "crate:cases", "crate:whole"]))
        .env("TMPDIR", &temporary)
        .env("TMP", &temporary)
        .env("TEMP", &temporary)
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    let kept = "  = note: it left files in ";
    let mut left: Vec<_> = fs::read_dir(&temporary)
        .unwrap()
        .map(|dir| {
            let dir = dir.unwrap().path();
            let note = format!("{kept}`{}`\n", dir.display());
            assert!(stderr.contains(&note), "{note}{stderr}");
            fs::read_to_string(dir.join("left")).unwrap()
        })
        .collect();
    left.sort_unstable();
    assert_eq!(stderr.matches(kept).count(), left.len(), "{stderr}");
    assert_eq!(left, ["case", "whole"]);
}

/// Contract: on macOS, with the default temporary directory of the user, a case binds a
/// Unix socket in its temporary directory at each depth where `cargo test` binds it. Catches a private directory below
/// that long default, whose name makes the path 12 bytes longer, so that the bind fails. Oracle: `sun_path` of macOS
/// holds 104 bytes with its terminating NUL, and `getconf DARWIN_USER_TEMP_DIR` gives the default. So under
/// `cargo test`, the socket path of the case is 103 bytes, the longest that binds.
#[cfg(target_os = "macos")]
#[test]
fn a_case_binds_a_socket_where_cargo_test_binds_it() {
    let scratch = Scratch::new("socket-depth");
    let getconf = Command::new("getconf").arg("DARWIN_USER_TEMP_DIR").output().unwrap();
    let default = String::from_utf8(getconf.stdout).unwrap();
    let default = default.trim_end().trim_end_matches('/');
    let name = "s".repeat(103 - default.len() - 1);
    let binds = "#[test]\nfn binds() {\n    let path = std::env::temp_dir().join(std::env::var(\"SOCKET\").unwrap());\n    \
                 std::os::unix::net::UnixListener::bind(&path).unwrap();\n    std::fs::remove_file(&path).unwrap();\n}\n";
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.binds]\nkind = \"test\"\npath = \"tests/binds.rs\"\n",
    );
    scratch.write("util/tests/binds.rs", binds);
    let output = (scratch.command(&["test", "crate:binds"]))
        .env("TMPDIR", default)
        .env("SOCKET", &name)
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stderr.ends_with(" · 1 test passed\n"), "{stderr}");
}

/// Contract: a group with `threads` bounds its cases across the binaries of a
/// run, and a group with `cores = "all"` gives each of its cases each token. A case outside each group runs beside the
/// others. Catches places of each binary alone, a case of a group that runs on the grant of its binary, and `cores`
/// that takes one token. Oracle: the written contract of `threads` and `cores`. Each grouped case fails when another
/// grouped case runs at once ([`grouped_cases`]). The case `meets` of each binary waits up to 30 s for the mark of the
/// other, so the two binaries run at once.
/// The two cases `meets` need two CPU slots at one time. Its own machine keeps both slots available.
#[test]
fn own_machine_a_group_bounds_its_cases_across_binaries() {
    let meets = "\n#[test]\nfn meets() {\n    let marks = marks(\"meets\");\n    \
                 std::fs::write(marks.join(env!(\"CARGO_CRATE_NAME\")), \"\").unwrap();\n    \
                 let end = std::time::Instant::now() + std::time::Duration::from_secs(30);\n    \
                 while std::fs::read_dir(&marks).unwrap().count() < 2 {\n        \
                 assert!(std::time::Instant::now() < end, \"the other binary does not run at once\");\n        \
                 std::thread::sleep(std::time::Duration::from_millis(10));\n    }\n}\n";
    let serial = "[test.groups.serial]\ntests = [\"test:grouped_*\"]\nthreads = 1\n";
    let scratch = grouped_cases("test-group", serial, meets);
    let output = scratch.sr(&["--format", "json", "test", "--set", "jobs=4"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let passed = [
        "a grouped_one passed",
        "a grouped_two passed",
        "a meets passed",
        "b grouped_one passed",
        "b grouped_two passed",
        "b meets passed",
    ];
    assert_eq!(
        (output.status.code(), case_outcomes(&stdout)),
        (Some(0), passed.map(str::to_owned).to_vec()),
        "{stdout}"
    );
    // A case of `whole` takes each token, so the run selects the grouped cases alone: a binary whose `meets` waits for
    // the other binary would hold the token that the case waits for.
    let whole = "[test.groups.whole]\ntests = [\"test:grouped_*\"]\ncores = \"all\"\n";
    scratch.write("subrosa.toml", &grouped_root(whole));
    let output = scratch.sr(&["--format", "json", "test", "--set", "jobs=4", "test:grouped_*"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let whole = passed.map(|case| case.replace("meets passed", "meets filtered"));
    assert_eq!(
        (output.status.code(), case_outcomes(&stdout)),
        (Some(0), whole.to_vec()),
        "{stdout}"
    );
}

/// A shared group keeps a process default and reuses the pair as one unit.
/// The isolated read fails twice with the same seed. The serial pair passes after installing the default.
/// SR5072 reports that comparison. An old history mark must never make `sr fix` change the manifest.
#[test]
fn a_shared_group_runs_the_cases_of_a_binary_in_one_process() {
    let scratch = Scratch::new("shared-process");
    scratch.write("subrosa.toml", &grouped_root(""));
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.util]\nkind = \"lib\"\ntest = false\ndoctest = false\n\n\
         [crates.state]\nkind = \"test\"\npath = \"cases/state.rs\"\n",
    );
    scratch.write(
        "util/cases/state.rs",
        "static DEFAULT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();\n\n\
         #[test]\nfn a_installs() {\n    DEFAULT.set(1).unwrap();\n}\n\n\
         #[test]\nfn b_reads() {\n    assert_eq!(DEFAULT.get(), Some(&1), \"no default is installed\");\n}\n",
    );
    let shared = "[test.groups.state]\ntests = [\"crate:state\"]\nprocess = \"shared\"\nthreads = 1\n";
    let mut ran = Vec::new();
    for (table, words) in [("", &[][..]), ("", &["--failed"][..]), (shared, &[][..])] {
        scratch.write("subrosa.toml", &grouped_root(table));
        let output = scratch.sr(&[&["--format", "json", "test", "--set", "jobs=1"][..], words].concat());
        let stdout = String::from_utf8(output.stdout).unwrap();
        let hints: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .filter(|diagnostic| diagnostic.get("code").text() == "SR5072")
            .map(|hint| {
                format!(
                    "{}\n{}",
                    hint.get("message").text(),
                    hint.get("help").texts().join("\n")
                )
            })
            .collect();
        ran.push((output.status.code(), case_outcomes(&stdout), hints));
        if table.is_empty() {
            let fixed = scratch.sr(&["--format", "json", "fix"]);
            assert_eq!(fixed.status.code(), Some(0), "{fixed:?}");
            assert_eq!(
                fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap(),
                grouped_root("")
            );
        }
    }
    let outcomes =
        |first: &str, second: &str| vec![format!("state a_installs {first}"), format!("state b_reads {second}")];
    let hint = "`b_reads` of the test `state` of `util` failed twice alone and passed after `a_installs` in one process\n\
                check which state the earlier test sets. Make each test set up the state it needs";
    assert_eq!(
        ran,
        [
            (Some(1), outcomes("passed", "failed"), vec![hint.to_owned()]),
            (Some(1), outcomes("filtered", "failed"), Vec::new()),
            (Some(0), outcomes("passed", "passed"), Vec::new()),
        ]
    );
    // The previous run of the shared group recorded both cases.
    let output = scratch.sr(&["--format", "json", "test"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let reused: Vec<_> = records(&stdout, "case")
        .into_iter()
        .map(Json::parse)
        .filter(|case| matches!(case.get("reused"), Json::Object(_)))
        .map(|case| case.get("name").text().to_owned())
        .collect();
    assert_eq!(
        (output.status.code(), reused),
        (Some(0), vec!["a_installs".to_owned(), "b_reads".to_owned()]),
        "{stdout}"
    );
    // The words of `sr test` choose the cases of the process: `b_reads` runs with no `a_installs` before it.
    let output = scratch.sr(&["--format", "json", "test", "test:b_reads"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let chosen = vec![
        "state a_installs filtered".to_owned(),
        "state b_reads failed".to_owned(),
    ];
    assert_eq!(
        (output.status.code(), case_outcomes(&stdout)),
        (Some(1), chosen),
        "{stdout}"
    );
}

/// Contract: the scratch directory that `CARGO_TARGET_TMPDIR` names to a test crate, `target/tmp`, exists after a build
/// of the test and when the test runs, as Cargo creates it. Catches a build or a run that creates no such directory, so
/// a write into it fails: the tests of autocfg `no_std` and of libloading failed so (compat, 2026-12-02). Also catches
/// the path `target/debug/tmp`. Oracle: the Cargo book, Environment variables: "Cargo initially creates this
/// directory", and `Layout::tmp` of Cargo, `tmp` beside the directory of each profile.
#[test]
fn a_test_writes_into_its_scratch_directory() {
    let scratch = Scratch::new("test-scratch");
    scratch.write("subrosa.toml", &grouped_root(""));
    scratch.write("util/subrosa.toml", "[package]\nname = \"util\"\n");
    scratch.write("util/src/lib.rs", "");
    scratch.write(
        "util/tests/main.rs",
        "#[test]\nfn writes() {\n    let dir = std::path::Path::new(env!(\"CARGO_TARGET_TMPDIR\"));\n    \
         assert!(dir.ends_with(\"target/tmp\"), \"{}\", dir.display());\n    \
         std::fs::write(dir.join(\"written\"), \"\").unwrap();\n}\n",
    );
    // A build of the tests creates it, as `cargo build --tests` does, so the test binary finds it outside `sr test`.
    let built = scratch.sr(&["build", "--kind", "test"]);
    assert_eq!(
        (built.status.code(), scratch.0.join("target/tmp").is_dir()),
        (Some(0), true)
    );
    fs::remove_dir(scratch.0.join("target/tmp")).unwrap();
    let output = scratch.sr(&["--format", "json", "test"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        (output.status.code(), case_outcomes(&stdout)),
        (Some(0), vec!["util writes passed".to_owned()]),
        "{stdout}"
    );
}

/// Contract: `--test-threads` after `--`, else `RUST_TEST_THREADS`, caps
/// the tokens of the test runs of the whole run, as `cargo test` runs one binary at a time. Catches a bound of each
/// binary alone, which runs a case of each binary at once. Oracle: the written contract. With a cap of 1, no two
/// grouped cases of [`grouped_cases`] run at once, also with no group.
#[test]
fn the_thread_bound_holds_across_binaries() {
    let scratch = grouped_cases("test-cap", "", "");
    let passed = [
        "a grouped_one passed",
        "a grouped_two passed",
        "b grouped_one passed",
        "b grouped_two passed",
    ];
    for (args, threads) in [(&["--", "--test-threads=1"][..], None), (&[][..], Some("1"))] {
        let mut command = scratch.command(&[&["--format", "json", "test", "--set", "jobs=4"], args].concat());
        if let Some(threads) = threads {
            command.env("RUST_TEST_THREADS", threads);
        }
        let output = command.output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            (output.status.code(), case_outcomes(&stdout)),
            (Some(0), passed.map(str::to_owned).to_vec()),
            "{args:?} {threads:?}\n{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// Each binary first marks its quick case. Its last case waits for the other binary's mark.
/// With two slots, the second binary can start only after the first returns a token and its share of the thread cap.
/// Run once with a job limit and once with the same limit on test threads.
/// The case `b_hold` of one binary holds one CPU slot, and the other binary needs another. Its own machine keeps both
/// slots available.
#[test]
fn own_machine_a_grant_gives_back_each_token_that_its_cases_do_not_use() {
    let more = "\n#[test]\nfn a_quick() {\n    \
                std::fs::write(marks(\"quick\").join(env!(\"CARGO_CRATE_NAME\")), \"\").unwrap();\n}\n\n\
                #[test]\nfn b_hold() {\n    let marks = marks(\"quick\");\n    \
                let end = std::time::Instant::now() + std::time::Duration::from_secs(60);\n    \
                while std::fs::read_dir(&marks).unwrap().count() < 2 {\n        \
                assert!(std::time::Instant::now() < end, \"`a_quick` of the other binary does not run\");\n        \
                std::thread::sleep(std::time::Duration::from_millis(10));\n    }\n}\n";
    let cases = [
        "a a_quick passed",
        "a b_hold passed",
        "a grouped_one filtered",
        "a grouped_two filtered",
        "b a_quick passed",
        "b b_hold passed",
        "b grouped_one filtered",
        "b grouped_two filtered",
    ];
    for (jobs, threads) in [("jobs=2", None), ("jobs=8", Some("2"))] {
        let scratch = grouped_cases("test-free-tokens", "", more);
        let mut command = scratch.command(&["--format", "json", "test", "--set", jobs, "test:a_quick", "test:b_hold"]);
        if let Some(threads) = threads {
            command.env("RUST_TEST_THREADS", threads);
        }
        let output = command.output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            (output.status.code(), case_outcomes(&stdout)),
            (Some(0), cases.map(str::to_owned).to_vec()),
            "{jobs} {threads:?}\n{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// Contract: when the last own case of a run ends, the grant gives back each token
/// but one for each process whose cleanup goes on. Catches a grant that keeps the tokens of its last cases until that
/// cleanup ends. Oracle: macOS counts a killed member of a process group until its parent, this test, reaps it. Each
/// binary of [`grouped_cases`] runs `first` and `second` on a grant of 2 of 3 tokens, so one binary waits. The test
/// keeps a member in the group of `first` of the binary that runs, and `second` ends after `first`. The grant then
/// keeps one token, so the other binary runs, and the run ends before the test reaps the member at 30 s.
#[cfg(target_os = "macos")]
#[test]
fn own_machine_the_last_case_of_a_grant_leaves_only_the_token_of_a_cleanup() {
    use std::os::unix::process::CommandExt;
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    assert!(
        cores >= 3,
        "the test needs 3 cores for 3 tokens, and this host has {cores}"
    );
    let more = "\nfn at(end: &str) -> std::path::PathBuf {\n    \
                marks(\"first\").join(String::from(env!(\"CARGO_CRATE_NAME\")) + end)\n}\n\n\
                fn wait(done: impl Fn() -> bool) {\n    \
                let end = std::time::Instant::now() + std::time::Duration::from_secs(60);\n    \
                while !done() {\n        \
                assert!(std::time::Instant::now() < end, \"the mark does not come\");\n        \
                std::thread::sleep(std::time::Duration::from_millis(10));\n    }\n}\n\n\
                #[test]\nfn first() {\n    \
                std::fs::write(at(\".tmp\"), std::env::temp_dir().to_str().unwrap()).unwrap();\n    \
                std::fs::write(at(\".part\"), std::process::id().to_string()).unwrap();\n    \
                std::fs::rename(at(\".part\"), at(\".pid\")).unwrap();\n    \
                wait(|| at(\".joined\").exists());\n}\n\n\
                #[test]\nfn second() {\n    \
                wait(|| at(\".pid\").exists());\n    \
                let temporary = std::fs::read_to_string(at(\".tmp\")).unwrap();\n    \
                wait(|| !std::path::Path::new(&temporary).exists());\n    \
                std::fs::write(marks(\"second\").join(env!(\"CARGO_CRATE_NAME\")), \"\").unwrap();\n}\n";
    let scratch = grouped_cases("test-cleanup", "", more);
    let piped = Stdio::piped;
    let mut command = scratch.command(&[
        "--format",
        "json",
        "test",
        "--set",
        "jobs=3",
        "test:first",
        "test:second",
    ]);
    let mut running = reaped::Reaped(Some(command.stdout(piped()).stderr(piped()).spawn().unwrap()));
    let marks = scratch.0.join("util/first");
    let (mut member, mut kept) = (reaped::Reaped(None), None);
    let started = std::time::Instant::now();
    while running.0.as_mut().unwrap().try_wait().unwrap().is_none() {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(120),
            "the run does not end"
        );
        for binary in ["a", "b"] {
            let joined = marks.join(format!("{binary}.joined"));
            let Ok(pid) = fs::read_to_string(marks.join(format!("{binary}.pid"))) else {
                continue;
            };
            if joined.exists() {
                continue;
            }
            if kept.is_none() {
                let mut sleep = Command::new("/bin/sleep");
                member.0 = Some(sleep.arg("600").process_group(pid.parse().unwrap()).spawn().unwrap());
                kept = Some(binary);
            }
            fs::write(joined, "").unwrap();
        }
        if let Some(held) = member
            .0
            .as_mut()
            .filter(|_| started.elapsed() > std::time::Duration::from_secs(30))
        {
            drop(held.kill());
            held.wait().unwrap();
            member.0 = None;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // The test reaps the member only at its deadline. So when the run ends first, the other binary ran beside the
    // cleanup.
    let beside = member.0.is_some();
    let output = running.0.take().unwrap().wait_with_output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let kept = kept.expect("a binary runs `first`");
    let other = if kept == "a" { "b" } else { "a" };
    let mut cases = [
        format!("{kept} first failed"),
        format!("{kept} grouped_one filtered"),
        format!("{kept} grouped_two filtered"),
        format!("{kept} second passed"),
        format!("{other} first passed"),
        format!("{other} grouped_one filtered"),
        format!("{other} grouped_two filtered"),
        format!("{other} second passed"),
    ];
    cases.sort();
    assert_eq!(
        (output.status.code(), case_outcomes(&stdout)),
        (Some(1), cases.to_vec()),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        beside,
        "the grant of `{kept}` keeps the token of a case that ended while one cleanup goes on"
    );
}

/// Contract: a case of a group waits for its place, then asks for a grant of its
/// own, and holds no token of its binary while it waits. The grant of a binary covers its own cases, and goes once they
/// end. Catches the deadlock of a case of a group that waits with the only token, which its binary holds. Oracle: with
/// one job, the run of three own cases and two cases of a group of `threads = 1` ends, and each case passes.
#[test]
fn a_case_of_a_group_takes_no_token_of_its_binary() {
    let scratch = Scratch::new("group-token");
    let root = format!(
        "[workspace]\nmembers = [\"app\"]\n\n[toolchain]\nchannel = \"{}\"\n\n[test]\ntimeout = 30\n\n\
         [test.groups.serial]\ntests = [\"test:grouped_*\"]\nthreads = 1\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write("app/subrosa.toml", "[package]\nname = \"app\"\n");
    scratch.write("app/src/main.rs", "fn main() {}\n");
    let cases: String = ["own_one", "own_two", "own_three", "grouped_one", "grouped_two"]
        .map(|name| format!("#[test]\nfn {name}() {{}}\n\n"))
        .concat();
    scratch.write("app/tests/main.rs", &cases);
    let piped = std::process::Stdio::piped;
    let mut running = scratch.command(&["--format", "json", "test", "--set", "jobs=1"]);
    let mut running = reaped::Reaped(Some(running.stdout(piped()).stderr(piped()).spawn().unwrap()));
    let started = std::time::Instant::now();
    while running.0.as_mut().unwrap().try_wait().unwrap().is_none() {
        let late = started.elapsed() > std::time::Duration::from_secs(120);
        assert!(!late, "the run waits for a token that its binary holds");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let output = running.0.take().unwrap().wait_with_output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let passed = [
        "app grouped_one passed",
        "app grouped_two passed",
        "app own_one passed",
        "app own_three passed",
        "app own_two passed",
    ];
    assert_eq!(
        (output.status.code(), case_outcomes(&stdout)),
        (Some(0), passed.map(str::to_owned).to_vec()),
        "{stdout}"
    );
}

/// Contract: a case takes each of its settings from the first group, in the order
/// of the manifest, that takes it and sets that key, else from the root `[test]`. SR5024 and SR5025 name the table that
/// sets the limit, as TOML writes its key. Catches the last group that wins, each key from the first group alone,
/// settings of the root alone, and a note that names `[test]` for the limit of a group. Oracle: values derived by hand
/// from the rule. `[test] timeout = 60`. Group `a` takes `test:slow_*` and sets `slow = 1`. Group `b` takes `slow_one`
/// and sets `slow = 30` and `retries = 1`. Group `"hangs alone"` takes `hangs` and sets `timeout = 1`. `slow_one` fails
/// on its first run, then sleeps 2 s and passes: it is flaky under `retries` of `b`, and slow under `slow` of `a`.
/// `hangs` sleeps 3 s. No case that passes runs near a timeout, so a slow host gives the same result. A failure by a
/// timeout gives the binary no run in one process (SR5072), which has no timeout for each case: so `slow_one` runs twice.
#[test]
fn a_case_takes_each_setting_from_its_first_group() {
    let scratch = Scratch::new("group-settings");
    let root = format!(
        "[workspace]\nmembers = [\"app\"]\n\n[toolchain]\nchannel = \"{}\"\n\n[test]\nreuse = false\ntimeout = 60\n\n\
         [test.groups.a]\ntests = [\"test:slow_*\"]\nslow = 1\n\n\
         [test.groups.b]\ntests = [\"test:slow_one\"]\nslow = 30\nretries = 1\n\n\
         [test.groups.\"hangs alone\"]\ntests = [\"test:hangs\"]\ntimeout = 1\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write("app/subrosa.toml", "[package]\nname = \"app\"\n");
    scratch.write("app/src/main.rs", "fn main() {}\n");
    // Each case appends its name to `RUNS` with one write, so the lines of cases that run at once stay whole.
    let cases = "use std::io::Write;\n\n\
                 fn ran(name: &str) -> usize {\n    let path = std::env::var(\"RUNS\").unwrap();\n    \
                 let mut runs = std::fs::OpenOptions::new().create(true).append(true).open(&path).unwrap();\n    \
                 runs.write_all(format!(\"{name}\\n\").as_bytes()).unwrap();\n    \
                 std::fs::read_to_string(&path).unwrap().lines().filter(|line| *line == name).count()\n}\n\n\
                 #[test]\nfn slow_one() {\n    assert!(ran(\"slow_one\") > 1, \"the first run fails\");\n    \
                 std::thread::sleep(std::time::Duration::from_secs(2));\n}\n\n\
                 #[test]\nfn hangs() {\n    std::thread::sleep(std::time::Duration::from_secs(3));\n}\n";
    scratch.write("app/tests/main.rs", cases);
    let runs = scratch.0.join("target").join("runs");
    let output = scratch.command(&["test"]).env("RUNS", &runs).output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let slow = "warning[SR5025]: a run of `slow_one` of the test `app` of `app` took longer than 1 s\n  \
                = note: `slow` in the `[test.groups.a]` table of the root `subrosa.toml` sets this limit\n";
    let flaky = "warning[SR5026]: `slow_one` of the test `app` of `app` failed, then passed on attempt 2 of 2\n";
    let timeout = "error[SR5024]: a run of `hangs` of the test `app` of `app` took longer than its timeout of 1 s\n  \
                   = note: subrosa stopped it, and each test that had not ended failed\n  \
                   = help: raise `timeout` in the `[test.groups.\"hangs alone\"]` table of the root `subrosa.toml`, or \
                   make the test end sooner\n";
    let mut ran: Vec<String> = fs::read_to_string(&runs)
        .unwrap_or_else(|error| panic!("cannot read the runs after {}: {error}\n{stderr}", output.status))
        .lines()
        .map(str::to_owned)
        .collect();
    ran.sort();
    assert_eq!(
        (
            output.status.code(),
            stderr
                .split_once(slow)
                .and_then(|(_, rest)| rest.strip_prefix("  = note: the longest attempt took "))
                .and_then(|rest| rest.split_once('.'))
                .and_then(|(seconds, _)| seconds.parse::<u64>().ok())
                .is_some_and(|seconds| seconds >= 2),
            stderr.contains(flaky),
            stderr.contains(timeout),
            ran
        ),
        (
            Some(1),
            true,
            true,
            true,
            vec!["slow_one".to_owned(), "slow_one".to_owned()]
        ),
        "{stderr}"
    );
}

/// SR5025 excludes the compile of a doctest even when the project sets no timeout.
/// The macro takes longer than the one-second limit. The test only compares two constants.
#[test]
fn slow_excludes_the_compile_of_a_doctest_without_a_timeout() {
    let scratch = Scratch::new("doctest-slow");
    scratch.root(&["mac"], "\n[test]\nslow = 1\n");
    scratch.write(
        "mac/subrosa.toml",
        "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\ntest = false\n",
    );
    scratch.write(
        "mac/src/lib.rs",
        "//! ```\n//! assert_eq!(mac::one!(), 1);\n//! ```\n\n#[proc_macro]\n\
         pub fn one(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
         std::thread::sleep(std::time::Duration::from_millis(1100));\n    \"1u8\".parse().unwrap()\n}\n",
    );
    let output = scratch.sr(&["test", "--format", "json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0));
    let passed = "mac mac/src/lib.rs - (line 1) passed".replace('/', std::path::MAIN_SEPARATOR_STR);
    assert_eq!(case_outcomes(&stdout), [passed]);
    assert_eq!(diagnostics_of(&stdout), Vec::new());
}

/// Contract (`timeout` and `slow` of `[test]`): a limit is the time of one test, so one process of N tests gets N times
/// the limit. The doctests of a library run in one process, and so do the tests of a group with `process = "shared"`.
/// The compile of rustdoc takes nothing from the limit. A test that hangs still ends its process. A pass that took longer
/// than the limit of one test stands for its next run. Catches a crate whose doctests pass with Cargo and stop here, a
/// slow warning for them, a hang with no end, and a pass that each `sr test` runs again. Oracle: the rule, by hand. With
/// one token, 8 tests of 0.3 s take 2.4 s, past the limit of 1 s and far below 8 s.
#[test]
fn a_process_of_many_tests_gets_the_limit_of_each_one() {
    let scratch = Scratch::new("limit-of-each");
    let root = |members: &str| {
        let root = format!(
            "[workspace]\nmembers = [{members}]\n\n[toolchain]\nchannel = \"{}\"\n\n[test]\ntimeout = 1\nslow = 1\n\n\
             [test.groups.one]\ntests = [\"kind:test\"]\nprocess = \"shared\"\n",
            pinned::channel()
        );
        scratch.write("subrosa.toml", &root);
    };
    root("\"util\", \"hangs\"");
    let nap = "std::thread::sleep(std::time::Duration::from_millis(300));";
    let (mut library, mut tests) = (String::new(), String::new());
    for at in 0..8 {
        writeln!(library, "/// ```\n/// {nap}\n/// ```\npub fn f{at}() {{}}\n").unwrap();
        writeln!(tests, "#[test]\nfn t{at}() {{\n    {nap}\n}}\n").unwrap();
    }
    scratch.write("util/subrosa.toml", "[package]\nname = \"util\"\n");
    scratch.write("util/src/lib.rs", &library);
    scratch.write("util/tests/main.rs", &tests);
    scratch.write("hangs/subrosa.toml", "[package]\nname = \"hangs\"\n");
    scratch.write(
        "hangs/src/lib.rs",
        "/// ```\n/// std::thread::sleep(std::time::Duration::from_secs(600));\n/// ```\npub fn f() {}\n",
    );
    age(&scratch.0);
    // The exit code, each coded message, and the outcome of each case of `util`.
    let run = || {
        let output = scratch.sr(&["test", "-j", "1", "--format", "json"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let told: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .map(|record| format!("{} {}", record.get("code").text(), record.get("message").text()))
            .collect();
        let cases: Vec<String> = (records(&stdout, "case").into_iter().map(Json::parse))
            .filter(|case| case.get("package").text() == "util")
            .map(|case| format!("{} {}", case.get("outcome").text(), *case.get("reused") != Json::Null))
            .collect();
        (output.status.code(), told, cases)
    };
    let hung = [
        "SR5025 a run of the doctests of `hangs` took longer than 1 s",
        "SR5024 a run of the doctests of `hangs` took longer than its timeout of 1 s for each test",
        "SR5077 `hangs/src/lib.rs - f (line 1)` of the doctests of `hangs` failed: SR5024",
        "SR5017 test failed · 1 of 17 tests failed",
    ];
    let passed = vec!["passed false".to_owned(); 16];
    let hung = hung.map(|said| said.replace('/', std::path::MAIN_SEPARATOR_STR));
    assert_eq!(run(), (Some(1), hung.to_vec(), passed));
    root("\"util\"");
    assert_eq!(run(), (Some(0), Vec::new(), vec!["passed true".to_owned(); 16]));
}

/// Contract (SR5077): a failed crate with `harness = false` shows the line of the last panic in its output, and the
/// command that runs the crate again. A harness that panics after its child panicked gives its own panic last. Catches
/// a failed custom harness with no location, and the location of the panic of its child. Oracle: the fixture, by hand.
/// `custom` runs the binary `app`, which panics at line 2 on the standard error that it inherits. Then `custom` panics
/// at line 3, column 5, and exits with 101.
#[test]
fn a_failed_custom_harness_shows_the_line_of_its_panic() {
    let scratch = Scratch::new("custom-panic");
    let root = format!(
        "[workspace]\nmembers = [\"app\"]\n\n[toolchain]\nchannel = \"{}\"\n\n[test]\nreuse = false\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[crates.custom]\nkind = \"test\"\npath = \"tests/custom.rs\"\nharness = false\n",
    );
    scratch.write("app/src/main.rs", "fn main() {\n    panic!(\"the child panics\");\n}\n");
    scratch.write(
        "app/tests/custom.rs",
        "fn main() {\n    std::process::Command::new(env!(\"CARGO_BIN_EXE_app\")).status().unwrap();\n    \
         panic!(\"the harness fails\");\n}\n",
    );
    let tested = scratch.sr(&["test"]);
    let stderr = String::from_utf8_lossy(&tested.stderr);
    let failed = "error[SR5077]: `custom` of the test `custom` of `app` failed: exit 101\n --> app/tests/custom.rs:3:5\n  |\n\
                  3 |     panic!(\"the harness fails\");\n  |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^ the test panicked here\n  |\n  \
                  = help: run it again with `sr test -p app crate:custom`\nRun `sr explain SR5077` for the explanation.\n";
    assert_eq!(
        (tested.status.code(), stderr.ends_with(failed)),
        (Some(1), true),
        "{stderr}"
    );
}

/// Contract: a group takes a custom harness by its crate, and a group of test
/// names takes none. A custom harness lists no case, so the plan names its one test by its crate.
/// Catches a run with no name of a test that each candidate group takes, so `retries` of a group of test
/// names reaches each custom harness. Oracle: the written contract. The harnesses `again` and `once` each fail on their
/// first run. The group `custom` takes `crate:again` and sets `retries = 1`. The group `names` takes
/// `test:*::postgres_*` and sets `retries = 1` too. So `again` passes as flaky after one retry, and `once` fails once.
#[test]
fn a_group_of_test_names_takes_no_custom_harness() {
    let scratch = Scratch::new("group-harness");
    let root = format!(
        "[workspace]\nmembers = [\"app\"]\n\n[toolchain]\nchannel = \"{}\"\n\n\
         [test]\nreuse = false\n\n[test.groups.names]\ntests = [\"test:*::postgres_*\"]\nretries = 1\n\n\
         [test.groups.custom]\ntests = [\"crate:again\"]\nretries = 1\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    let mut manifest = "[package]\nname = \"app\"\n".to_owned();
    // Each run of a harness appends its name to `RUNS` with one write, and the first run of each one fails.
    let harness = "use std::io::Write;\n\nfn main() {\n    let path = std::env::var(\"RUNS\").unwrap();\n    \
                   let mut runs = std::fs::OpenOptions::new().create(true).append(true).open(&path).unwrap();\n    \
                   runs.write_all(concat!(env!(\"CARGO_CRATE_NAME\"), \"\\n\").as_bytes()).unwrap();\n    \
                   let ran = std::fs::read_to_string(&path).unwrap();\n    \
                   let ran = ran.lines().filter(|line| *line == env!(\"CARGO_CRATE_NAME\")).count();\n    \
                   assert!(ran > 1, \"the first run fails\");\n}\n";
    for name in ["again", "once"] {
        writeln!(
            manifest,
            "\n[crates.{name}]\nkind = \"test\"\npath = \"harness/{name}.rs\"\nharness = false"
        )
        .unwrap();
        scratch.write(&format!("app/harness/{name}.rs"), harness);
    }
    scratch.write("app/subrosa.toml", &manifest);
    scratch.write("app/src/main.rs", "fn main() {}\n");
    let runs = scratch.0.join("target").join("runs");
    let output = scratch
        .command(&["--format", "json", "test"])
        .env("RUNS", &runs)
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let flaky: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
        .filter(|diagnostic| diagnostic.get("code").text() == "SR5026")
        .map(|diagnostic| diagnostic.get("message").text().to_owned())
        .collect();
    let mut ran: Vec<String> = fs::read_to_string(&runs).unwrap().lines().map(str::to_owned).collect();
    ran.sort();
    assert_eq!(
        (output.status.code(), flaky, ran),
        (
            Some(1),
            vec!["the test `again` of `app` failed, then passed on attempt 2 of 2".to_owned()],
            vec!["again".to_owned(), "again".to_owned(), "once".to_owned()]
        ),
        "{stdout}"
    );
}

/// Contract: the doctests of a library in a group with
/// `threads` run at most one doctest for each place of the group and for each job. libtest gets
/// `--test-threads` with that count in place of a `--test-threads` of the arguments, and before `RUST_TEST_THREADS`.
/// Catches a count of places above the job count, and an argument or a variable that runs more doctests at once than
/// the group has places. Oracle: the written contract. Each doctest marks itself for 300 ms, then counts the marks, and
/// fails above `MOST`. With 2 jobs and `threads = 8`, at most 2 of the 4 doctests run at once. With `threads = 1` and 4
/// threads in the argument or in the variable, 1 doctest runs at a time.
#[test]
fn a_run_of_one_process_takes_the_threads_of_its_group() {
    let scratch = Scratch::new("group-doctests");
    let mut library = "static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);\n\n\
                       pub fn at_most() {\n    let dir = std::path::PathBuf::from(std::env::var(\"MARKS\").unwrap());\n    \
                       let most: usize = std::env::var(\"MOST\").unwrap().parse().unwrap();\n    \
                       let (process, next) = (std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));\n    \
                       let mark = dir.join(format!(\"{process}-{next}\"));\n    \
                       std::fs::write(&mark, \"\").unwrap();\n    \
                       std::thread::sleep(std::time::Duration::from_millis(300));\n    \
                       let running = std::fs::read_dir(&dir).unwrap().count();\n    \
                       std::fs::remove_file(&mark).unwrap();\n    \
                       assert!(running <= most, \"{running} doctests ran at once, above {most}\");\n}\n"
        .to_owned();
    for name in ["one", "two", "three", "four"] {
        writeln!(
            library,
            "\n/// ```\n/// util::at_most();\n/// ```\npub fn {name}() {{}}"
        )
        .unwrap();
    }
    scratch.write("util/src/lib.rs", &library);
    let marks = scratch.0.join("target").join("marks");
    fs::create_dir_all(&marks).unwrap();
    let doctests = |threads: &str, args: &[&str], at_once: &str, variable: Option<&str>| {
        let root = format!(
            "[workspace]\nmembers = [\"util\"]\n\n[toolchain]\nchannel = \"{}\"\n\n\
             [test.groups.docs]\ntests = [\"kind:doctest\"]\nthreads = {threads}\n",
            pinned::channel()
        );
        scratch.write("subrosa.toml", &root);
        let mut command = scratch.command(&[&["--format", "json", "test"], args].concat());
        command.env("MARKS", &marks).env("MOST", at_once);
        if let Some(threads) = variable {
            command.env("RUST_TEST_THREADS", threads);
        }
        let output = command.output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        (output.status.code(), case_outcomes(&stdout), stdout)
    };
    // rustdoc names each doctest by its path from the root, with the separator of the host as Cargo gives it, and the
    // line of its fence: 15, then 5 lines more for each.
    let passed: Vec<String> = [("four", 30), ("one", 15), ("three", 25), ("two", 20)]
        .map(|(name, line)| {
            format!("util util/src/lib.rs - {name} (line {line}) passed").replace('/', std::path::MAIN_SEPARATOR_STR)
        })
        .to_vec();
    for (threads, args, at_once, variable) in [
        ("8", &["--set", "jobs=2"][..], "2", None),
        ("1", &["--set", "jobs=4", "--", "--test-threads=4"][..], "1", None),
        ("1", &["--set", "jobs=4"][..], "1", Some("4")),
    ] {
        let (code, cases, stdout) = doctests(threads, args, at_once, variable);
        assert_eq!((code, cases), (Some(0), passed.clone()), "{threads} {args:?}\n{stdout}");
    }
}

/// Contract: the root `[test]` sets how `sr test` runs each case of a test binary, each in a
/// process of its own. `timeout` stops the process of a case, which fails with SR5024, and so does its `test` record.
/// A case that the arguments do not select runs no process and is filtered. `slow` warns of a slower case with SR5025.
/// `retries` runs each failed case again, up to that many times: a case that then passes is flaky, passes, and SR5026
/// names it, and a case that fails each time stays failed. A filtered run starts no shared comparison.
/// With `--no-capture`, each case gives one line of
/// human output as it ends. The option gives the harness `--nocapture` and prints the output of each passing case.
/// An edit of `[test]` keys no action. SR5077 shows where a failed case panicked, not where a child process
/// of it panicked, and its command names the seed that `--seed` gives it.
/// Catches a deadline that never reaches the process, a build that reads `[test]` and keys each action again, a
/// filtered case that fails with the timeout, a retry that masks a deterministic failure, a retry of a passed case, a
/// flaky pass that no warning names, output that stays hidden, and the location of the panic of a child process.
/// Oracle: the fixture, by hand: `flaky` fails on its first run alone, `fails` fails on each run, `hangs` sleeps 60 s,
/// `naps` sleeps 2 s, and `prints` prints one line. With `retries = 2`, `fails` runs three times and `flaky` twice.
/// `fails` runs the binary `app`, which panics on the standard error
/// that it inherits, then panics at line 19, column 5. Its failure names the seed of that run.
#[test]
fn the_test_table_times_out_warns_and_retries_each_test_binary() {
    let scratch = Scratch::new("test-table");
    let root = format!(
        "[workspace]\nmembers = [\"app\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("app/subrosa.toml", "[package]\nname = \"app\"\n");
    scratch.write("app/src/main.rs", "fn main() {\n    panic!(\"the child panics\");\n}\n");
    // Each case appends its name to `RUNS` with one write, so the lines of cases that run at once stay whole.
    let cases = "use std::io::Write;\n\n\
                 fn ran(name: &str) -> usize {\n    let path = std::env::var(\"RUNS\").unwrap();\n    \
                 let mut runs = std::fs::OpenOptions::new().create(true).append(true).open(&path).unwrap();\n    \
                 runs.write_all(format!(\"{name}\\n\").as_bytes()).unwrap();\n    \
                 std::fs::read_to_string(&path).unwrap().lines().filter(|line| *line == name).count()\n}\n\n\
                 #[test]\nfn flaky() {\n    assert!(ran(\"flaky\") > 1, \"the first run fails\");\n}\n\n\
                 #[test]\nfn fails() {\n    ran(\"fails\");\n    \
                 std::process::Command::new(env!(\"CARGO_BIN_EXE_app\")).status().unwrap();\n    \
                 panic!(\"each run fails\");\n}\n\n\
                 #[test]\nfn hangs() {\n    std::thread::sleep(std::time::Duration::from_secs(60));\n}\n\n\
                 #[test]\nfn naps() {\n    std::thread::sleep(std::time::Duration::from_secs(2));\n}\n\n\
                 #[test]\nfn prints() {\n    println!(\"visible output\");\n}\n";
    scratch.write("app/tests/main.rs", cases);
    age(&scratch.0);
    let runs = scratch.0.join("target").join("runs");
    let test = |table: &str, args: &[&str]| {
        scratch.write("subrosa.toml", &format!("{root}\n[test]\n{table}"));
        let mut command = scratch.command(&[&["test"], args].concat());
        let output = command.env("RUNS", &runs).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        (output.status.code(), stderr, String::from_utf8(output.stdout).unwrap())
    };
    let (code, stderr, _) = test("retries = 2\n", &["--seed", "1", "--", "flaky", "fails"]);
    let flaky = "warning[SR5026]: `flaky` of the test `app` of `app` failed with seed 0000000000000001, then passed on attempt 2 of 3 with seed 0000000000000001\n  \
                 = note: subrosa counts a flaky test as passed\n";
    let failed = "error[SR5077]: `fails` of the test `app` of `app` failed: exit 101\n  --> app/tests/main.rs:19:5\n   |\n\
                  19 |     panic!(\"each run fails\");\n   |     ^^^^^^^^^^^^^^^^^^^^^^^^^ the test panicked here\n   |\n   \
                  = help: run it again with `sr test -p app crate:app kind:test test:fails --seed 0000000000000001 -- flaky fails`\nRun `sr explain SR5077` for the explanation.\n";
    assert_eq!(
        (code, stderr.contains(flaky), stderr.ends_with(failed)),
        (Some(1), true, true),
        "{stderr}"
    );
    let mut ran: Vec<String> = fs::read_to_string(&runs).unwrap().lines().map(str::to_owned).collect();
    ran.sort();
    assert_eq!(ran, ["fails", "fails", "fails", "flaky", "flaky"]);
    assert!(!stderr.lines().any(|line| line.contains("app::test/app")), "{stderr}");
    let (code, _, stdout) = test("timeout = 1\n", &["--format", "json", "--seed", "5eed", "--", "hangs"]);
    // Only the runs read `[test]`, so its edit keys no action: the event log ends each action as reused at its start,
    // as the `build` record of its outcome counts it, and holds the two runs.
    let build = Json::parse(records(&stdout, "build")[0]);
    let timings = String::from_utf8(scratch.sr(&["query", "timings", "--format", "json"]).stdout).unwrap();
    let timings = Json::parse(timings.lines().next().unwrap());
    let counts = ["compiled", "reused", "test_runs"].map(|key| timings.get(key));
    assert_eq!(counts, [&Json::Number(0), build.get("reused"), &Json::Number(2)]);
    let records: Vec<Json> = stdout.lines().map(Json::parse).collect();
    let of = |kind: &str, keys: &[&str]| -> Vec<String> {
        (records.iter().filter(|record| record.get("type").text() == kind))
            .filter(|record| record.get("crate").text() == "app" && record.get("kind").text() == "test")
            .map(|record| {
                keys.iter()
                    .map(|key| record.get(key).text())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    };
    let (cases, tests) = (of("case", &["name", "outcome"]), of("test", &["status"]));
    let codes: Vec<(&str, &str, Vec<&str>, Vec<&str>)> = (records.iter())
        .filter(|record| record.get("type").text() == "diagnostic")
        .map(|record| {
            let texts = |key: &str| record.get(key).texts();
            (
                record.get("code").text(),
                record.get("message").text(),
                texts("notes"),
                texts("help"),
            )
        })
        .collect();
    let timeout = (
        "SR5024",
        "a run of `hangs` of the test `app` of `app` took longer than its timeout of 1 s",
        vec!["subrosa stopped it, and each test that had not ended failed"],
        vec!["raise `timeout` in the `[test]` table of the root `subrosa.toml`, or make the test end sooner"],
    );
    let failed = (
        "SR5077",
        "`hangs` of the test `app` of `app` failed: SR5024",
        Vec::new(),
        vec!["run it again with `sr test -p app crate:app kind:test test:hangs --seed 0000000000005eed -- hangs`"],
    );
    let counted = ("SR5017", "test failed · 1 of 1 test failed", Vec::new(), Vec::new());
    let selected = [
        "fails filtered",
        "flaky filtered",
        "hangs failed",
        "naps filtered",
        "prints filtered",
    ];
    assert_eq!(
        (code, cases, tests, codes),
        (
            Some(1),
            selected.map(str::to_owned).to_vec(),
            vec!["SR5024".to_owned()],
            vec![timeout, failed, counted]
        ),
        "{stdout}"
    );
    let (code, stderr, _) = test("slow = 1\n", &["--", "naps"]);
    let slow = "warning[SR5025]: a run of `naps` of the test `app` of `app` took longer than 1 s\n  \
                = note: `slow` in the `[test]` table of the root `subrosa.toml` sets this limit\n";
    assert_eq!((code, stderr.matches(slow).count()), (Some(0), 1), "{stderr}");
    let shown = "Output of `prints` of the test `app` of `app` (exit 0):\n";
    let (code, stderr, _) = test("", &["--", "prints"]);
    assert_eq!(
        (code, stderr.contains(shown), stderr.contains("visible output")),
        (Some(0), false, false),
        "{stderr}"
    );
    let (code, stderr, _) = test("", &["--no-capture", "--", "prints"]);
    let output = stderr.split_once(shown).map(|(_, output)| output);
    assert_eq!(
        (code, output.is_some_and(|output| output.contains("visible output\n"))),
        (Some(0), true),
        "{stderr}"
    );
}

/// Contract: in a profile that aborts, `sr test` runs the doctests of a library, as `cargo test` does. rustdoc builds a
/// doctest to unwind, so the library that it links unwinds too, as each crate that a test links does. Catches doctests
/// that link the library of the profile, so each fails with "requires panic strategy `abort`". Oracle: `cargo test`
/// with `[profile.dev] panic = "abort"`, which `test` inherits, run by hand with the pinned toolchain, passes the
/// doctest of `util`.
#[test]
fn sr_test_runs_the_doctests_in_a_profile_that_aborts() {
    let scratch = Scratch::new("doctest-abort");
    let root = manifest(&["util", "app"], "\n");
    scratch.write("subrosa.toml", &format!("{root}[profile.test]\npanic = \"abort\"\n"));
    let lib = "/// ```\n/// assert_eq!(util::greet(), \"hi\");\n/// ```\n\
               pub fn greet() -> &'static str {\n    \"hi\"\n}\n";
    scratch.write("util/src/lib.rs", lib);
    let output = scratch.sr(&["--format", "json", "test"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let cases: Vec<String> = (records(&stdout, "case").into_iter().map(Json::parse))
        .map(|case| ["crate", "name", "outcome"].map(|key| case.get(key).text()).join(" "))
        .collect();
    assert_eq!(
        (output.status.code(), cases),
        // rustdoc names a doctest by the path of its file, with the separator of the host, as Cargo shows it.
        (
            Some(0),
            vec!["util util/src/lib.rs - greet (line 1) passed".replace('/', std::path::MAIN_SEPARATOR_STR)]
        ),
        "{stdout}"
    );
}

/// A child without a terminal leads its own session and reads standard input from the null device.
/// Each formatter checks its open descriptor before a Rust runtime can reopen it.
/// Each crate gets its own marker after the check, so one child cannot hide a failure of the other.
#[cfg(unix)]
#[test]
fn a_child_with_no_terminal_leads_its_own_session() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new("fmt-session");
    scratch.root(&["util", "app"], super::RUSTFMT);
    let bare = scratch.0.join("bare");
    let rustc = format!("#!/bin/sh\nexec '{}/bin/rustc' \"$@\"\n", pinned::sysroot());
    scratch.write("bare/bin/rustc", &rustc);
    fs::set_permissions(bare.join("bin/rustc"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::create_dir_all(bare.join("lib/rustlib")).unwrap();
    scratch.write(
        "session.c",
        r#"#include <libgen.h>
#include <stdio.h>
#include <sys/stat.h>
#include <unistd.h>

int main(int argc, char **argv) {
    struct stat input, device;
    char byte;
    if (fstat(STDIN_FILENO, &input) || stat("/dev/null", &device) ||
        input.st_dev != device.st_dev || input.st_ino != device.st_ino || read(STDIN_FILENO, &byte, 1) != 0) {
        fputs("standard input must read EOF from /dev/null\n", stderr);
        return 1;
    }
    if (getsid(0) != getpid()) {
        fputs("the formatter must lead its own session\n", stderr);
        return 1;
    }
    if (argc < 2 || chdir(dirname(argv[argc - 1])) || mkdir("session-checked", 0700)) {
        perror("session-checked");
        return 1;
    }
    return 0;
}
"#,
    );
    let built = std::process::Command::new("cc")
        .current_dir(&scratch.0)
        .args(["session.c", "-o", "bare/bin/rustfmt"])
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let key = format!("toolchains.{}={}", pinned::channel(), bare.display());
    let output = scratch.sr(&["--set", &key, "fmt", "--check"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    for dir in ["app/src", "util/src"] {
        assert!(scratch.0.join(dir).join("session-checked").is_dir(), "{dir}");
    }
}

/// A whole-library doctest run starts rustdoc once, including when a selector takes the whole library.
/// This catches an extra rustdoc that links one executable only to list its cases.
/// The run reports both case names in order, including the compile-only case.
/// The fixture declares both doctest names.
#[test]
fn sr_test_starts_one_rustdoc_for_the_doctests_of_a_library() {
    let scratch = Scratch::new("doctest-once");
    scratch.root(&["util"], "[test]\nreuse = false\n");
    let lib = "/// ```\n/// assert_eq!(util::b(), 2);\n/// ```\npub fn b() -> u32 {\n    2\n}\n\n\
               /// ```no_run\n/// util::a();\n/// ```\npub fn a() {}\n";
    scratch.write("util/src/lib.rs", lib);
    let trace = scratch.0.join("trace.json");
    for selector in [None, Some("kind:doctest")] {
        let mut args = vec!["--trace", trace.to_str().unwrap(), "--format", "json", "test"];
        args.extend(selector);
        let output = scratch.sr(&args);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let cases: Vec<String> = (records(&stdout, "case").into_iter().map(Json::parse))
            .map(|case| ["name", "outcome"].map(|key| case.get(key).text()).join(" "))
            .collect();
        let spans = fs::read_to_string(&trace).unwrap();
        // A process span takes the file name of its program, which has the suffix of a program of the host.
        let span = format!(r#"{{"name":"rustdoc{}","cat":"process""#, std::env::consts::EXE_SUFFIX);
        let rustdocs = spans.matches(&span).count();
        let named = |line: &str| line.replace('/', std::path::MAIN_SEPARATOR_STR);
        assert_eq!(
            (output.status.code(), cases, rustdocs),
            (
                Some(0),
                vec![
                    named("util/src/lib.rs - a (line 8) - compile passed"),
                    named("util/src/lib.rs - b (line 1) passed"),
                ],
                1
            ),
            "{stdout}"
        );
    }
}

/// Doctests run on one thread for each job, because a thread can wait for a process or a timer. They request only the
/// tokens that their last run used: its CPU time divided by its elapsed time, rounded up. Catches one thread for the
/// whole run after a start with one free token, or after a run that waited for most of its time. Oracle: the five jobs
/// and the CPU times of the notes, by hand. A cap of the threads bounds them by the tokens, so the thread argument that
/// the local rustdoc records then gives the request.
#[cfg(unix)]
#[test]
fn a_run_of_doctests_asks_for_the_tokens_that_its_last_run_used() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new("doctest-cpu");
    scratch.root(&["util"], "");
    let doctest = |name: &str| format!("/// ```\n/// util::{name}();\n/// ```\npub fn {name}() {{}}\n\n");
    scratch.write("util/src/lib.rs", &["a", "b", "c", "d", "e"].map(doctest).concat());
    let (linked, log) = (scratch.0.join("linked"), scratch.0.join("rustdoc.log"));
    super::support::linked(&linked, pinned::sysroot(), &[]);
    let rustdoc = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}/bin/rustdoc' \"$@\"\n",
        log.display(),
        pinned::sysroot()
    );
    scratch.write("linked/bin/rustdoc", &rustdoc);
    fs::set_permissions(linked.join("bin/rustdoc"), fs::Permissions::from_mode(0o755)).unwrap();
    let key = format!("toolchains.{}={}", pinned::channel(), linked.display());
    let test = |args: &[&str]| {
        fs::remove_file(&log).unwrap_or_default();
        let output = scratch.sr(&[&["--set", &key, "--set", "jobs=5", "test"], args].concat());
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(0), "{stderr}");
        let threads: Vec<String> = (fs::read_to_string(&log).unwrap().lines())
            .flat_map(|line| line.split(' ').filter(|arg| arg.starts_with("--test-threads=")))
            .map(str::to_owned)
            .collect();
        threads
    };
    // Gives the note of the doctests a time of 1 s, no peak, and the CPU time `cpu`. The BLAKE3 digest of the note is its
    // end.
    let forge = |cpu: u64| {
        let (note, mut bytes, at) = doctest_note(&scratch);
        bytes.truncate(bytes.len() - 32);
        assert_eq!(bytes[at] & 0b10, 0b10, "the note records a CPU time");
        bytes[at] &= !1;
        for (field, value) in [1_000_000, 0, cpu].into_iter().enumerate() {
            let start = at + 1 + field * 8;
            bytes[start..start + 8].copy_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(subrosa::digest::B3::of(&bytes).as_bytes());
        fs::write(&note, bytes).unwrap();
    };
    assert_eq!(test(&[]), ["--test-threads=5"]);
    let slots = std::thread::available_parallelism().unwrap().get();
    for (cpu, tokens) in [(500_000, 1), (2_500_000, 3), (9_000_000, 4)] {
        forge(cpu);
        let capped = test(&["--", "--test-threads=4"]);
        assert_eq!(capped, [format!("--test-threads={}", slots.min(tokens))]);
        forge(cpu);
        assert_eq!(test(&[]), ["--test-threads=5"]);
    }
}

/// The history note of the doctests of a fixture, its bytes, and the start of its payload. The key comes first and ends
/// with the target, the profile, and no features. The payload starts with its flags (bit 0 a peak, bit 1 a CPU time),
/// then the time, the peak, and the CPU time as `u64` each, little-endian.
fn doctest_note(scratch: &Scratch) -> (PathBuf, Vec<u8>, usize) {
    let after = |bytes: &[u8], word: &[u8]| Some(bytes.windows(word.len()).position(|at| at == word)? + word.len());
    (fs::read_dir(scratch.0.join("store/history-v7")).unwrap().flatten())
        .find_map(|entry| {
            let note = fs::read(entry.path()).unwrap();
            let target = after(&note, b" doctest ")?;
            let start = target + after(&note[target..], b" test ")?;
            Some((entry.path(), note, start))
        })
        .unwrap()
}

/// Contract: the note of a run of one process holds the time from its grant to its end, so a run that
/// waited for its grant asks for the tokens that its processes used, as a run with no wait does. Catches a time that
/// holds the wait, which lowers the CPU over the time, so the run gets fewer tokens after each wait. Oracle, by hand:
/// `--test-threads=1` gives the test runs one thread, and the case `holds` of the library sleeps 6 s on it. On the
/// second run, the run unit with the longest case starts first, so the doctests wait for their grant until `holds` ends.
/// Their record of the run lasts that wait longer than the time of their note. The test expects only 1 s of the 6 s,
/// because a loaded host starts the doctests later.
/// The run of the library and the run of the doctests hold two CPU slots at one time. Its own machine keeps both
/// slots available.
#[test]
fn own_machine_a_run_that_waits_for_its_grant_records_the_time_of_its_processes() {
    let scratch = Scratch::new("doctest-wait");
    scratch.root(&["util"], "[test]\nreuse = false\n");
    let lib = "/// ```\n/// util::a();\n/// ```\npub fn a() {}\n\n\
               #[test]\nfn holds() {\n    std::thread::sleep(std::time::Duration::from_secs(6));\n}\n";
    scratch.write("util/src/lib.rs", lib);
    // The time of the record of the doctests, then the time of their note.
    let test = || {
        let output = scratch.sr(&["--format", "json", "test", "--", "--test-threads=1"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        let record = (records(&stdout, "test").into_iter().map(Json::parse))
            .find(|record| record.get("harness").text() == "doctest")
            .unwrap();
        let Json::Number(duration) = record.get("duration") else {
            panic!("{stdout}");
        };
        let (_, note, at) = doctest_note(&scratch);
        (*duration, u64::from_le_bytes(note[at + 1..at + 9].try_into().unwrap()))
    };
    test();
    let (duration, micros) = test();
    assert!(duration > micros + 1_000_000, "{duration} {micros}");
}

/// The JSON string of `text`.
fn quoted(text: &str) -> String {
    let mut w = subrosa::format::json::Writer::new();
    w.string(text);
    w.finish()
}

/// One line of an edit set: `path`, the SHA-256 of `base`, and `content`.
pub(super) fn edit_line(path: &str, base: Option<&[u8]>, content: Option<&str>) -> String {
    let base = base.map_or_else(
        || "null".to_owned(),
        |base| quoted(&subrosa::digest::Sha256::of(base).to_string()),
    );
    let content = content.map_or_else(|| "null".to_owned(), quoted);
    format!("{{\"path\":{},\"base\":{base},\"content\":{content}}}\n", quoted(path))
}

/// Each `diagnostic` record of `stdout`, without the members that name its run: `operation`, `action`, `reused`, and
/// `sources`.
pub(super) fn diagnostics_of(stdout: &str) -> Vec<Json> {
    (records(stdout, "diagnostic").into_iter().map(Json::parse))
        .map(|record| match record {
            Json::Object(members) => Json::Object(
                (members.into_iter())
                    .filter(|(key, _)| !matches!(key.as_str(), "operation" | "action" | "reused" | "sources"))
                    .collect(),
            ),
            other => other,
        })
        .collect()
}

/// The members of the object `json`, by name.
pub(super) fn keys(json: &Json) -> Vec<&str> {
    match json {
        Json::Object(members) => members.iter().map(|(key, _)| key.as_str()).collect(),
        _ => Vec::new(),
    }
}

/// Waits until `path` exists while `child` runs. A child that ends first fails the test with the text of `log`.
pub(super) fn await_file(path: &Path, child: &mut std::process::Child, log: &Path) {
    await_until(|| path.exists(), child, log);
}

/// Waits until `done` holds while `child` runs, for at most 300 s. A child that ends first fails the test with the text
/// of `log`.
pub(super) fn await_until(done: impl Fn() -> bool, child: &mut std::process::Child, log: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    while !done() {
        let ended = child.try_wait().unwrap();
        let text = || fs::read_to_string(log).unwrap_or_default();
        assert!(ended.is_none() && std::time::Instant::now() < deadline, "{}", text());
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// A changed expectation must run its case. Its sibling in the same test binary needs no runner slot.
/// The expected diagnostics come from Cargo with trybuild. Removing coverage must restore both runs.
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        target_os = "linux",
        target_env = "gnu",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "windows", target_env = "msvc", target_arch = "x86_64"),
))]
#[test]
fn an_affected_compile_fail_case_enters_the_runner_only_when_its_inputs_change() {
    let scratch = Scratch::new("affected-compile-fail");
    trybuild_stand_in(&scratch);
    scratch.write(".gitignore", "/store/\n/target/\n");
    let mut manifest =
        "[package]\nname = \"util\"\ntest-layout = \"cargo\"\n\n[test-deps]\ntrybuild = { path = \"../trybuild\" }\n"
            .to_owned();
    let mut binary = "#[test]\nfn ordinary() {}\n".to_owned();
    for (case, marker) in [("left", "^^^^^^^^^^^^^^^^^^^^^^"), ("right", "^^^^^^^^^^^^^^^^^^^^^^^")] {
        let path = format!("tests/ui/{case}.rs");
        write!(
            manifest,
            "\n[crates.{case}]\nkind = \"ui\"\nfail = [\"{path}\"]\nreplaces = {{ crate = \"c\", test = \"{case}\" }}\n"
        )
        .unwrap();
        write!(
            binary,
            "#[test]\nfn {case}() {{\n    let t = trybuild::TestCases::new();\n    t.compile_fail(\"{path}\");\n}}\n"
        )
        .unwrap();
        let source = format!("fn main() {{ compile_error!(\"{case}\"); }}");
        scratch.write(&format!("util/{path}"), &format!("{source}\n"));
        let expected = format!("error: {case}\n --> {path}:1:13\n  |\n1 | {source}\n  |             {marker}\n");
        scratch.write(&format!("util/tests/ui/{case}.stderr"), &expected);
    }
    scratch.write("util/subrosa.toml", &manifest);
    scratch.write("util/tests/c.rs", &binary);
    let run = |flags: &[&str]| {
        let output = scratch.sr(&[&["--format", "json", "test", "-p", "util"][..], flags].concat());
        let stdout = String::from_utf8(output.stdout).unwrap();
        let cases: Vec<_> = super::case_fields(&stdout, ["name", "outcome"])
            .into_iter()
            .filter(|row| row.starts_with("tests/ui/"))
            .collect();
        (output.status.code(), cases, stdout)
    };
    let (code, baseline, stdout) = run(&[]);
    assert_eq!(
        (code, baseline),
        (
            Some(0),
            vec![
                "tests/ui/left.rs passed".to_owned(),
                "tests/ui/right.rs passed".to_owned()
            ]
        ),
        "{stdout}"
    );
    super::git::run(&scratch.0, &["init", "-q"]);
    super::git::run(&scratch.0, &["add", "-A"]);
    super::git::run(&scratch.0, &["commit", "-qm", "two compile-fail cases"]);
    scratch.write("util/tests/ui/right.stderr", "planted failure\n");
    let (code, selected, stdout) = run(&["--since", "HEAD"]);
    assert_eq!(
        (code, selected),
        (
            Some(1),
            vec![
                "tests/ui/left.rs omitted".to_owned(),
                "tests/ui/right.rs failed".to_owned()
            ]
        ),
        "{stdout}"
    );
    let inventory = records(&stdout, "actions");
    let header = Json::parse(inventory[0]);
    let actions = header.get("crates").texts();
    let runner = actions.iter().rposition(|name| *name == "tests/ui/left.rs").unwrap();
    assert!(
        records(&stdout, "event")
            .iter()
            .all(|row| Json::parse(row).get("action") != &Json::Number(runner as u64)),
        "{stdout}"
    );
    let human = scratch.sr(&["test", "-p", "util", "--since", "HEAD"]);
    let text = String::from_utf8(human.stderr).unwrap();
    assert_eq!(human.status.code(), Some(1), "{text}");
    assert!(
        text.contains("Omitted `tests/ui/left.rs`") && text.contains("right.stderr"),
        "{text}"
    );
    let (code, full, _) = run(&[]);
    assert_eq!(
        (code, full.clone()),
        (
            Some(1),
            vec![
                "tests/ui/left.rs passed".to_owned(),
                "tests/ui/right.rs failed".to_owned()
            ]
        )
    );
    fs::remove_dir_all(scratch.0.join("store/history-v7")).unwrap();
    let (code, widened, _) = run(&["--since", "HEAD"]);
    assert_eq!((code, widened), (Some(1), full));
}
