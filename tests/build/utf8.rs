//! Paths, names, and values that are not UTF-8.

use super::Scratch;
use super::diagnostics_of;
use super::git;
use super::json::Json;
use super::old_rustc;
use super::publishable;
use super::records;
use super::required;
use super::summary;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;

/// Contract: a compile that fails shows what rustc wrote outside its JSON diagnostics in the note of SR5003 for its
/// crate, as rustc wrote it, with how rustc ended. Catches each line of rustc that is not JSON dropped, so a compile
/// fails with no cause: an internal compiler error, which is a panic of rustc, and an error of the command line of
/// rustc. Oracle: the output of each case, run by hand. `-Z treat-err-as-bug=1` turns the first error into an internal
/// compiler error. rustc 1.78 refuses edition 2024 with one line of text.
#[test]
fn a_failed_compile_shows_what_rustc_wrote_outside_its_diagnostics() {
    // The notes of the SR5003 record of the JSON Lines `stdout` that start with the crate `util`.
    let unsaid = |stdout: &[u8]| -> Vec<String> {
        let stdout = String::from_utf8_lossy(stdout);
        let failed = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .find(|diagnostic| diagnostic.get("code").text() == "SR5003")
            .unwrap();
        (failed.get("notes").texts().into_iter())
            .filter(|note| note.starts_with("`util`"))
            .map(str::to_owned)
            .collect()
    };
    let wrote =
        |code: u8| format!("`util` failed: it exited with code {code}. rustc wrote this outside its diagnostics:\n");
    let scratch = Scratch::new("ice");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    // For a backtrace, rustc opens its symbols. On Windows that changes the time of a file of the toolchain, which the
    // other tests share. So rustc writes none, and no report file.
    let settings =
        "\n[profile.dev]\nrustflags = [\"-Ztreat-err-as-bug=1\"]\n\n[env]\nRUST_BACKTRACE = \"0\"\nRUSTC_ICE = \"0\"\n";
    scratch.write("subrosa.toml", &(root + settings));
    scratch.write("util/src/lib.rs", "pub fn greet() -> &'static str {\n    1\n}\n");
    let output = scratch.sr(&["check", "--format", "json"]);
    assert_eq!(output.status.code(), Some(1));
    let ice = unsaid(&output.stdout);
    assert_eq!(ice.len(), 1, "{ice:?}");
    assert!(ice[0].starts_with(&wrote(101)), "{}", ice[0]);
    for line in ["aborting due to `-Z treat-err-as-bug=1`", "query stack during panic:"] {
        assert!(ice[0].contains(line), "{}", ice[0]);
    }
    assert!(ice[0].ends_with("end of query stack"), "{}", ice[0]);
    // The build toolchain is the old compiler, so no minimum of `rust-version` refuses the edition first (SR4021).
    let (release, sysroot) = old_rustc();
    let scratch = Scratch::new("old-edition");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    let root = (root.lines())
        .map(|line| {
            if line.starts_with("channel = ") {
                format!("channel = \"{release}\"\n")
            } else {
                format!("{line}\n")
            }
        })
        .collect::<String>();
    scratch.write("subrosa.toml", &root);
    scratch.write("util/subrosa.toml", "[package]\nname = \"util\"\nedition = \"2024\"\n");
    let local = format!("toolchains.{release}={sysroot}");
    let output = scratch.sr(&["--set", &local, "check", "--format", "json"]);
    assert_eq!(output.status.code(), Some(1));
    let edition =
        "error: the crate requires edition 2024, but the latest edition supported by this Rust version is 2021";
    assert_eq!(unsaid(&output.stdout), [wrote(1) + edition]);
}

/// Contract: each rustc refuses an argument that is not UTF-8, and the compile of each member names the real path of
/// the root. So a build below a root whose path is not UTF-8 gets SR5050 before its first action, and no compile
/// starts. The diagnostic names the root, the cause, the directory whose name is not UTF-8, and the fix. The same files
/// below a path that is UTF-8 build. Catches a compile below such a root, which fails with a panic of rustc for each
/// crate (SR5003), a refusal that names no directory to rename, and a refusal of a root whose path is UTF-8. Oracle:
/// the pinned rustc, run by hand, panics in `std::env::args` on such an argument, and rustc 1.78 writes "argument 6 is
/// not valid Unicode". The name of the directory above the root holds the byte 0xFF on Unix, and a lone surrogate on
/// Windows. Each shows as one U+FFFD, which the test joins by hand to the real path of the scratch directory, with no
/// `\\?\` prefix on Windows. The trace holds one `attempt` span for each start of an action: none for a refusal, and
/// two for the build of the two crates. On macOS the case proves the refusal of APFS ([`not_utf8_name`]) and ends.
#[test]
fn a_root_whose_path_is_not_utf8_starts_no_build() {
    let scratch = Scratch::new("root-bytes");
    let above = scratch.0.join(not_utf8_name());
    if !made(fs::create_dir(&above)) {
        return;
    }
    // The root is below the directory whose name is not UTF-8, so the diagnostic names two directories.
    let root = above.join("ws");
    for file in [
        "subrosa.toml",
        "util/subrosa.toml",
        "util/src/lib.rs",
        "app/subrosa.toml",
        "app/src/main.rs",
    ] {
        fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
        fs::copy(scratch.0.join(file), root.join(file)).unwrap();
    }
    // The real path of the scratch directory is UTF-8. The two names below it come by hand.
    let base = fs::canonicalize(&scratch.0).unwrap();
    #[cfg(windows)]
    let base = PathBuf::from(base.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
    let sep = std::path::MAIN_SEPARATOR;
    let named = format!("{}{sep}\u{FFFD}", base.display());
    let attempts = |trace: &Path| {
        (fs::read_to_string(trace).unwrap())
            .matches("\"name\":\"attempt\",\"cat\":\"execution\"")
            .count()
    };
    for command in ["check", "build", "test"] {
        let trace = scratch.0.with_extension("root.json");
        let output = scratch
            .command(&["--trace", trace.to_str().unwrap(), command, "--format", "json"])
            .current_dir(&root)
            .output()
            .unwrap();
        let message = format!("the path of the project root `{named}{sep}ws` is not UTF-8");
        let named = format!("the name of the directory `{named}` is not UTF-8");
        let cause = "rustc takes no argument that is not UTF-8, and each compile of a member names the root";
        let help = "rename that directory, or move the project below a path that is UTF-8";
        let refused = record_of("SR5050", &message, &[cause, &named], &[help]);
        assert_eq!(
            (reported(&output), attempts(&trace)),
            ((Some(1), vec![refused]), 0),
            "sr {command}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    let trace = scratch.0.with_extension("built.json");
    let built = scratch.sr(&["--trace", trace.to_str().unwrap(), "build"]);
    assert_eq!(
        (summary(&built), attempts(&trace)),
        ("profile=dev · 2 compiled, 0 reused\n".to_owned(), 2)
    );
}

/// A directory name that is not UTF-8: the byte 0xFF on Unix, and a lone surrogate on Windows. Each shows as one U+FFFD.
fn not_utf8_name() -> std::ffi::OsString {
    #[cfg(unix)]
    return std::os::unix::ffi::OsStringExt::from_vec(vec![0xff]);
    #[cfg(windows)]
    return std::os::windows::ffi::OsStringExt::from_wide(&[0xd800]);
}

/// Whether the host made the entry of `made`, whose name is not UTF-8. APFS refuses such a name with error 92
/// (`EILSEQ`), so on macOS the case proves that refusal and ends.
fn made(made: std::io::Result<()>) -> bool {
    if cfg!(target_os = "macos") {
        let refused = made.unwrap_err().raw_os_error();
        assert_eq!(refused, Some(92), "APFS refuses each name that is not UTF-8");
        return false;
    }
    made.unwrap();
    true
}

/// Contract: a package names its directory as text, and each rustc refuses an argument that is not UTF-8. So a `*` of
/// `members` that takes a directory with a `subrosa.toml` and a name that is not UTF-8 gets SR1011. The diagnostic
/// names the pattern, the member, the cause, and the directory to rename. Each command gets it, also one that builds
/// nothing, so no plan holds a lossy name. A directory of such a name with no `subrosa.toml` is no member, as each
/// other directory: the plan then holds the other members. Catches a member with a lossy name, whose compile fails with
/// "couldn't find file" of rustc for another path (SR5003), and a refusal of a directory that is no member. Oracle: the
/// fixture by hand. On macOS the case proves the refusal of APFS ([`not_utf8_name`]) and ends.
#[test]
fn a_member_directory_whose_name_is_not_utf8_is_sr1011() {
    let scratch = Scratch::new("member-bytes");
    let member = scratch.0.join("crates").join(not_utf8_name());
    fs::create_dir_all(scratch.0.join("crates/good/src")).unwrap();
    if !made(fs::create_dir(&member)) {
        return;
    }
    scratch.root(&["util", "app", "crates/*"], "");
    scratch.write("crates/good/subrosa.toml", "[package]\nname = \"good\"\n");
    scratch.write("crates/good/src/lib.rs", "pub fn one() -> u8 {\n    1\n}\n");
    fs::create_dir(member.join("src")).unwrap();
    fs::write(member.join("subrosa.toml"), "[package]\nname = \"odd\"\n").unwrap();
    fs::write(member.join("src/lib.rs"), "pub fn two() -> u8 {\n    2\n}\n").unwrap();
    for command in [&["check"][..], &["check", "--plan"]] {
        let output = scratch.sr(&[command, &["--format", "json"]].concat());
        let message = "the pattern `crates/*` of `members` takes `crates/\u{FFFD}`, whose path is not UTF-8";
        let cause = "rustc takes no argument that is not UTF-8, and each compile of a member names its directory";
        let refused = record_of("SR1011", message, &[cause], &["rename the directory `crates/\u{FFFD}`"]);
        assert_eq!(reported(&output), (Some(1), vec![refused]), "sr {command:?}");
    }
    fs::remove_file(member.join("subrosa.toml")).unwrap();
    let planned = scratch.sr(&["check", "--plan", "--format", "json"]);
    let stdout = String::from_utf8_lossy(&planned.stdout);
    let mut packages: Vec<String> = (records(&stdout, "unit").into_iter())
        .map(|unit| Json::parse(unit).get("package").text().to_owned())
        .collect();
    packages.sort();
    packages.dedup();
    assert_eq!(
        (planned.status.code(), packages),
        (Some(0), ["app", "good", "util"].map(String::from).to_vec())
    );
}

/// The code, the message, the notes, and the help of a `diagnostic` record.
type Reported = (String, String, Vec<String>, Vec<String>);

/// Each `diagnostic` record of the JSON output of `output` ([`Reported`]), with its exit code.
fn reported(output: &Output) -> (Option<i32>, Vec<Reported>) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let texts = |json: &Json, key| json.get(key).texts().into_iter().map(str::to_owned).collect();
    let shown = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
        .map(|json| {
            let (code, message) = (
                json.get("code").text().to_owned(),
                json.get("message").text().to_owned(),
            );
            (code, message, texts(&json, "notes"), texts(&json, "help"))
        })
        .collect();
    (output.status.code(), shown)
}

/// One record of [`reported`], from text.
fn record_of(code: &str, message: &str, notes: &[&str], help: &[&str]) -> Reported {
    let owned = |texts: &[&str]| texts.iter().map(|text| (*text).to_owned()).collect();
    (code.to_owned(), message.to_owned(), owned(notes), owned(help))
}

/// Contract: a crate and a case of a `ui` crate take their path from their file, and each rustc refuses an argument
/// that is not UTF-8. Cargo skips a conventional crate file whose name is not UTF-8, and trybuild skips such a case. So
/// subrosa skips them too, and each build warns of each with SR5067, which names the path, what the skip leaves out,
/// and the name to change. The other crates and cases build and run. Catches SR1005 for the lossy name of the crate, an
/// error that fails a project that builds under Cargo, a skip with no warning, and a crate or a case of the lossy name,
/// which rustc does not find. Oracle: the fixture by hand. On macOS the case proves the refusal of APFS
/// ([`not_utf8_name`]) and ends.
#[test]
fn a_crate_or_a_case_whose_name_is_not_utf8_is_skipped_with_sr5067() {
    let scratch = Scratch::new("crate-bytes");
    let odd = |dir: &str| scratch.0.join(dir).join(not_utf8_name()).with_extension("rs");
    fs::create_dir_all(scratch.0.join("util/src/bin")).unwrap();
    if !made(fs::write(odd("util/src/bin"), "fn main() {}\n")) {
        return;
    }
    let warned = |command: &str, path: &str, cause: &str| {
        let output = scratch.sr(&[command, "--format", "json"]);
        let (message, help) = (format!("the path `{path}` is not UTF-8"), format!("rename `{path}`"));
        let warning = record_of("SR5067", &message, &[cause], &[&help]);
        assert_eq!(reported(&output), (Some(0), vec![warning]), "sr {command}");
    };
    let crate_cause = "rustc takes no argument that is not UTF-8, so no crate takes this file, as Cargo takes none";
    warned("check", "util/src/bin/\u{FFFD}.rs", crate_cause);
    fs::remove_file(odd("util/src/bin")).unwrap();
    let ui = "[package]\nname = \"util\"\n\n[crates.ui]\nkind = \"ui\"\npass = [\"tests/pass/*.rs\"]\n";
    scratch.write("util/subrosa.toml", ui);
    scratch.write("util/tests/pass/a.rs", "fn main() {}\n");
    fs::write(odd("util/tests/pass"), "fn main() {}\n").unwrap();
    let case_cause =
        "rustc takes no argument that is not UTF-8, so the `ui` crate `ui` runs no case of it, as trybuild runs none";
    warned("test", "util/tests/pass/\u{FFFD}.rs", case_cause);
}

/// Contract: a registry archive holds each path as UTF-8 text. So `sr package` refuses a file that it selects whose
/// path is not UTF-8 with SR5067, as Cargo refuses it ("non-utf8 path in source directory"). The diagnostic names the
/// path, the cause, and the two fixes. `exclude` leaves the file out, and the archive then holds the other files.
/// Catches an archive that leaves such a file out in silence. Oracle: the fixture by hand: `include = ["assets/*"]`
/// takes each file of `assets`, and `exclude = ["*.bin"]` takes the lossy name of the file. On macOS the case proves
/// the refusal of APFS ([`not_utf8_name`]) and ends.
#[test]
fn sr_package_refuses_a_file_whose_path_is_not_utf8() {
    let scratch = Scratch::new("package-bytes");
    publishable(&scratch, "\"app\"");
    scratch.write("app/assets/logo.png", "png\n");
    if !made(fs::write(
        scratch.0.join("app/assets").join(not_utf8_name()).with_extension("bin"),
        "bin\n",
    )) {
        return;
    }
    let manifest = fs::read_to_string(scratch.0.join("app/subrosa.toml")).unwrap() + "include = [\"assets/*\"]\n";
    scratch.write("app/subrosa.toml", &manifest);
    let help = ["rename `assets/\u{FFFD}.bin`", "or leave it out with `exclude`"];
    let cause = "a registry archive holds each path as UTF-8 text";
    let refused = record_of("SR5067", "the path `assets/\u{FFFD}.bin` is not UTF-8", &[cause], &help);
    let listed = scratch.sr(&["package", "--list", "--format", "json"]);
    assert_eq!(reported(&listed), (Some(1), vec![refused]));
    scratch.write("app/subrosa.toml", &(manifest + "exclude = [\"*.bin\"]\n"));
    let listed = scratch.sr(&["package", "--list", "--format", "json"]);
    let stdout = String::from_utf8_lossy(&listed.stdout);
    let assets: Vec<String> = (records(&stdout, "file").into_iter().map(Json::parse))
        .map(|file| file.get("path").text().to_owned())
        .filter(|path| path.starts_with("assets/"))
        .collect();
    assert_eq!(
        (listed.status.code(), assets),
        (Some(0), vec!["assets/logo.png".to_owned()])
    );
}

/// Contract: `members` holds each path as text. So `sr new` in a directory of the workspace whose name is not UTF-8
/// refuses the new member with SR5067, as Cargo refuses it ("invalid unicode component in path"). The diagnostic names
/// the path of the member and the directory to rename, and the command writes no file. Catches the lossy path of the
/// member in `members`, which names another directory. Oracle: the fixture by hand. On macOS the case proves the
/// refusal of APFS ([`not_utf8_name`]) and ends.
#[test]
fn sr_new_refuses_a_member_whose_path_is_not_utf8() {
    let scratch = Scratch::new("new-bytes");
    let dir = scratch.0.join(not_utf8_name());
    if !made(fs::create_dir(&dir)) {
        return;
    }
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    let output = scratch
        .command(&["new", "tool", "--format", "json"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let cause = "`members` holds each path as text, and rustc takes no argument that is not UTF-8";
    let refused = record_of(
        "SR5067",
        "the path `\u{FFFD}/tool` is not UTF-8",
        &[cause],
        &["rename `\u{FFFD}`"],
    );
    assert_eq!(reported(&output), (Some(1), vec![refused]));
    let now = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    assert_eq!((now, dir.join("tool").exists()), (root, false));
}

/// The text of a Rust function `odd` that gives the name of [`not_utf8_name`].
const ODD: &str = "fn odd() -> std::ffi::OsString {\n    #[cfg(unix)]\n    return \
                   std::os::unix::ffi::OsStringExt::from_vec(vec![0xff]);\n    #[cfg(windows)]\n    return \
                   std::os::windows::ffi::OsStringExt::from_wide(&[0xd800]);\n}\n";

/// Contract: each action and each test run gets the exact value of
/// each variable of the host, also one that is not UTF-8, as Cargo gives it. A `PATH` with a directory whose name is
/// not UTF-8 then builds, tests, and formats: a build script and a test see that directory in `PATH`, and a test sees a
/// variable of such a value. The second build reuses each result: the key of each run names the search through `PATH`
/// and each path that a link examines in that directory by its exact bytes. Catches SR0016 for `PATH` in each build, in
/// the check of a search, and in `sr fmt`, a test that sees such a variable as unset, and a run that keeps no result.
/// Oracle: the fixture by hand, which rustfmt keeps as it is. The directory holds the byte 0xFF on Unix and a lone
/// surrogate on Windows, as [`not_utf8_name`] gives it. It does not exist, so macOS runs the case too.
#[test]
fn a_value_that_is_not_utf8_reaches_each_action_and_each_test_as_its_bytes() {
    let scratch = Scratch::new("value-bytes");
    let seen = "let path = std::env::var_os(\"PATH\").unwrap();\n    \
                assert!(std::env::split_paths(&path).any(|dir| dir.file_name() == Some(odd().as_os_str())));\n";
    let script =
        format!("{ODD}\nfn main() {{\n    {seen}    std::process::Command::new(\"rustc\").output().unwrap();\n}}\n");
    scratch.write("util/build.rs", &script);
    let test = format!(
        "{ODD}\n#[test]\nfn sees_the_bytes() {{\n    {seen}    assert_eq!(std::env::var_os(\"SR_ODD\"), Some(odd()));\n}}\n"
    );
    scratch.write("util/tests/main.rs", &test);
    let host = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::env::split_paths(&host).chain([scratch.0.join(not_utf8_name())]);
    let path = std::env::join_paths(dirs).unwrap();
    let run = |args: &[&str]| {
        let mut command = scratch.command(args);
        let output = command
            .env("PATH", &path)
            .env("SR_ODD", not_utf8_name())
            .output()
            .unwrap();
        (
            output.status.code(),
            summary(&output),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let built = run(&["build"]);
    assert_eq!(
        (built.0, built.1),
        (Some(0), "profile=dev · 4 compiled, 0 reused\n".to_owned()),
        "{}",
        built.2
    );
    let again = run(&["build"]);
    assert_eq!(
        (again.0, again.1),
        (Some(0), "profile=dev · 0 compiled, 4 reused\n".to_owned()),
        "{}",
        again.2
    );
    let tested = run(&["test"]);
    assert_eq!(tested.0, Some(0), "{}", tested.2);
    let formatted = run(&["fmt", "--check"]);
    assert_eq!(formatted.0, Some(0), "{}", formatted.2);
}

/// Contract (macOS): subrosa takes the exact value of `SDKROOT`, `DEVELOPER_DIR`, and each
/// variable that names a C tool, as Cargo takes it. So a check, which links nothing, passes with each such value not
/// UTF-8. Catches SR0016 for each of them. Oracle: the pinned Cargo, run by hand, checks the fixture with these values.
#[test]
fn a_check_takes_each_xcode_variable_that_is_not_utf8() {
    let scratch = Scratch::new("xcode-bytes");
    let mut command = scratch.command(&["check"]);
    for name in ["SDKROOT", "DEVELOPER_DIR", "CC"] {
        command.env(name, not_utf8_name());
    }
    let output = command.output().unwrap();
    assert_eq!(
        (output.status.code(), summary(&output)),
        (Some(0), "profile=dev · 2 compiled, 0 reused\n".to_owned()),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Contract: each managed MSVC link names the program of subrosa in `-C linker=`, and rustc
/// takes no argument that is not UTF-8. So a program of subrosa whose path is not UTF-8 links each binary with the lld
/// of the toolchain, and the build passes, as Cargo passes there. Catches a managed link of such a program, for which
/// rustc refuses its argument, so each link fails. Oracle: the binary prints `hi`, the text of the fixture.
#[cfg(windows)]
#[test]
fn a_program_whose_path_is_not_utf8_links_each_binary() {
    let scratch = Scratch::new("program-bytes");
    let program = scratch.0.with_extension("bin").join(not_utf8_name()).join("sr.exe");
    fs::create_dir_all(program.parent().unwrap()).unwrap();
    fs::copy(crate::support::executable(), &program).unwrap();
    let sr = scratch.command(&["run", "-p", "app"]);
    let mut command = Command::new(&program);
    command.args(sr.get_args()).current_dir(&scratch.0).env_clear();
    command.envs(sr.get_envs().filter_map(|(name, value)| Some((name, value?))));
    let output = command.output().unwrap();
    let shown = (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    );
    assert_eq!(
        shown,
        (Some(0), "hi\n".to_owned()),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Contract: `sr fmt` checks and rewrites each crate root below a root whose path is not UTF-8, with the `rustfmt.toml`
/// of the root. rustfmt reads its arguments as text, so it gets the path of that file from the root, its working
/// directory. Catches an absolute `--config-path` below such a root, for which rustfmt panics (SR5019 with a note that
/// names no directory), and a run that does not read the configuration. Only a spelling of the root that is not its
/// real path, as an 8.3 form of `TEMP`, gives the rewrite that absolute path, so the Windows lane proves that defect.
/// Oracle: the fixture by hand. With `hard_tabs = true`, rustfmt indents with a tab, so each crate root of the fixture,
/// which four spaces indent, drifts. On macOS the case proves the refusal of APFS ([`not_utf8_name`]) and ends.
#[test]
fn sr_fmt_reads_the_configuration_below_a_root_whose_path_is_not_utf8() {
    let scratch = Scratch::new("fmt-bytes");
    scratch.root(&["util", "app"], super::RUSTFMT);
    let above = scratch.0.join(not_utf8_name());
    if !made(fs::create_dir(&above)) {
        return;
    }
    let root = above.join("ws");
    for file in [
        "subrosa.toml",
        "util/subrosa.toml",
        "util/src/lib.rs",
        "app/subrosa.toml",
        "app/src/main.rs",
    ] {
        fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
        fs::copy(scratch.0.join(file), root.join(file)).unwrap();
    }
    fs::write(root.join("rustfmt.toml"), "hard_tabs = true\n").unwrap();
    let fmt = |args: &[&str]| {
        let args = [&["fmt"][..], args, &["--format", "json"]].concat();
        let output = scratch.command(&args).current_dir(&root).output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let shown: Vec<(String, Vec<String>)> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .map(|shown| {
                let mut notes: Vec<String> = shown.get("notes").texts().into_iter().map(str::to_owned).collect();
                notes.sort();
                (shown.get("code").text().to_owned(), notes)
            })
            .collect();
        (output.status.code(), shown)
    };
    let drifts = ["`app/src/main.rs` drifts", "`util/src/lib.rs` drifts"].map(String::from);
    assert_eq!(
        fmt(&["--check"]),
        (Some(1), vec![("SR5018".to_owned(), drifts.to_vec())])
    );
    assert_eq!(fmt(&[]), (Some(0), Vec::new()));
    assert_eq!(
        ["util/src/lib.rs", "app/src/main.rs"].map(|file| fs::read_to_string(root.join(file)).unwrap()),
        [
            "pub fn greet() -> &'static str {\n\t\"hi\"\n}\n",
            "fn main() {\n\tprintln!(\"{}\", util::greet());\n}\n"
        ]
    );
}

/// Contract: a build script gets each variable that it declares with `rerun-if-env-changed` as the host has it, also a
/// value that is not UTF-8, as Cargo gives it. Its result keys that exact value and the exact name of each path that it
/// reads. So a warm build starts nothing. A change of the value, also to no value and back, runs the script again or
/// takes the result of that value. An edit of the file that it read runs it again. Catches SR0016 for a value that
/// Cargo passes, a lossy or an absent value in the script, and a script that starts twice in each build. Also catches a
/// run that keeps no result for such a value or such a name, and a key of their lossy text: then a change between two
/// such values reuses the earlier run, and the key of the path checks the file `data/\u{FFFD}` beside it, so its edit
/// runs nothing. Oracle: the build script of `app` writes each unit of the value that it gets and the text of the file
/// that it reads into its output, and the binary prints them. The bytes on Unix, and the UTF-16 units on Windows, where
/// a value and a name that are not UTF-8 hold a lone surrogate ([`not_utf8_name`]). On macOS, where APFS refuses such a
/// name, the script finds no file and keys its absence. The first build starts the script twice, because only its
/// output declares the variable. The pinned Cargo, run by hand, passes the same bytes.
#[test]
fn a_build_script_keeps_its_result_for_a_value_and_a_path_that_are_not_utf8() {
    use std::ffi::OsString;
    #[cfg(unix)]
    let (one, two) = {
        use std::os::unix::ffi::OsStringExt;
        (
            (OsString::from_vec(vec![0xff]), "Some([255])"),
            (OsString::from_vec(vec![0xfe]), "Some([254])"),
        )
    };
    #[cfg(windows)]
    let (one, two) = {
        use std::os::windows::ffi::OsStringExt;
        (
            (OsString::from_wide(&[0xd800]), "Some([55296])"),
            (OsString::from_wide(&[0xdc00]), "Some([56320])"),
        )
    };
    let scratch = Scratch::new("odd-inputs");
    let data = scratch.0.join("app/data");
    fs::create_dir_all(&data).unwrap();
    let read = match made(fs::write(data.join(not_utf8_name()), "one")) {
        true => "Some(\"one\")",
        false => "None",
    };
    fs::write(data.join("\u{FFFD}"), "other").unwrap();
    scratch.write(
        "app/build.rs",
        &format!(
            "{ODD}\nfn main() {{\n    println!(\"cargo::rerun-if-env-changed=DATA\");\n    \
             let units: Option<Vec<u32>> = std::env::var_os(\"DATA\").map(|value| {{\n        \
             #[cfg(unix)]\n        \
             return std::os::unix::ffi::OsStrExt::as_bytes(&*value).iter().map(|&unit| unit.into()).collect();\n        \
             #[cfg(windows)]\n        \
             return std::os::windows::ffi::OsStrExt::encode_wide(&*value).map(u32::from).collect();\n    }});\n    \
             let read = std::fs::read_to_string(std::path::Path::new(\"data\").join(odd())).ok();\n    \
             std::fs::write(std::env::var(\"OUT_DIR\").unwrap() + \"/data.txt\", format!(\"{{units:?}} {{read:?}}\"))\n        \
             .unwrap();\n}}\n"
        ),
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{} {}\", util::greet(), include_str!(concat!(env!(\"OUT_DIR\"), \"/data.txt\")));\n}\n",
    );
    // Runs a build with `DATA` as `data`. Gives its summary, the count of the starts of the build script, and what the
    // binary prints.
    let build = |data: Option<&OsString>| {
        let trace = scratch.0.with_extension("odd.json");
        let mut command = scratch.command(&["--trace", trace.to_str().unwrap(), "build"]);
        if let Some(data) = data {
            command.env("DATA", data);
        }
        let built = command.output().unwrap();
        assert_eq!(
            built.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let starts = (fs::read_to_string(&trace).unwrap().split("\"name\":\"").skip(1))
            .filter(|span| span.starts_with("build_script_build") && span.contains("\",\"cat\":\"process\""))
            .count();
        let app = Command::new(scratch.0.join("target/debug/app")).output().unwrap();
        (
            summary(&built),
            starts,
            String::from_utf8_lossy(&app.stdout).into_owned(),
        )
    };
    let built = |compiled: &str, starts: usize, (units, read): (&str, &str)| {
        (
            format!("profile=dev · {compiled}\n"),
            starts,
            format!("hi {units} {read}\n"),
        )
    };
    let changed = "ran, because the variable `DATA` changed";
    assert_eq!(build(Some(&one.0)), built("4 compiled, 0 reused", 2, (one.1, read)));
    assert_eq!(scratch.why_scripts_ran(), ["ran, because it has no earlier result"; 2]);
    assert_eq!(build(Some(&one.0)), built("0 compiled, 4 reused", 0, (one.1, read)));
    assert_eq!(build(Some(&two.0)), built("2 compiled, 2 reused", 1, (two.1, read)));
    assert_eq!(scratch.why_scripts_ran(), [changed]);
    assert_eq!(build(None), built("2 compiled, 2 reused", 1, ("None", read)));
    assert_eq!(scratch.why_scripts_ran(), [changed]);
    assert_eq!(build(None), built("0 compiled, 4 reused", 0, ("None", read)));
    // Each value has its result, so a build with the first value again takes the results of the first build.
    assert_eq!(build(Some(&one.0)), built("0 compiled, 4 reused", 0, (one.1, read)));
    if cfg!(target_os = "macos") {
        return;
    }
    fs::write(data.join(not_utf8_name()), "two").unwrap();
    let two_read = "Some(\"two\")";
    assert_eq!(build(Some(&one.0)), built("2 compiled, 2 reused", 1, (one.1, two_read)));
    assert_eq!(
        scratch.why_scripts_ran(),
        ["ran, because the file `app/data/\u{FFFD}` changed"]
    );
}

/// A repository for the plans of `sr ci`: `app` links `util`, which states `rust-version` 1.78 and has a
/// doctest and the test `greet`. The policy requires `check`, `test`, `features`, `msrv`, and `fmt`. The store and
/// `target/` are ignored. Its one commit holds each file, also the lock with the toolchain of the MSRV context, which
/// the old compiler of `local` gives.
pub(super) fn ci_fixture(name: &str, local: &str) -> Scratch {
    let scratch = required(name, r#"["check", "test", "features", "msrv", "fmt"]"#);
    let util = "[package]\nname = \"util\"\nedition = \"2021\"\nrust-version = \"1.78\"\n\n\
                [crates.greet]\nkind = \"test\"\npath = \"tests/greet.rs\"\n";
    scratch.write("util/subrosa.toml", util);
    scratch.write(
        "util/src/lib.rs",
        "/// ```\n/// assert_eq!(util::greet(), \"hi\");\n/// ```\npub fn greet() -> &'static str {\n    \"hi\"\n}\n",
    );
    scratch.write(
        "util/tests/greet.rs",
        "#[test]\nfn greets() {\n    assert_eq!(util::greet(), \"hi\");\n}\n",
    );
    scratch.write(".gitignore", "/store/\n/target/\n");
    assert_eq!(scratch.sr(&["--set", local, "check", "--msrv"]).status.code(), Some(0));
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    scratch
}

/// Each `assignment` record of the JSON Lines `stdout` as `(<item>, <shard>, <obligation> <crate> <kind>[ test][ msrv
/// <release>])`, in order. An item of a whole obligation names only its obligation.
pub(super) fn assignments(stdout: &str) -> Vec<(String, u64, String)> {
    (records(stdout, "assignment").into_iter().map(Json::parse))
        .map(|record| {
            let (unit, context) = (record.get("unit"), record.get("context"));
            let mut work = record.get("obligation").text().to_owned();
            if unit != &Json::Null {
                write!(work, " {} {}", unit.get("crate").text(), unit.get("kind").text()).unwrap();
                if unit.get("test") == &Json::Bool(true) {
                    work += " test";
                }
            }
            if let Json::Text(release) = context.get("msrv") {
                write!(work, " msrv {release}").unwrap();
            }
            let shard = match record.get("shard") {
                Json::Number(shard) => *shard,
                _ => u64::MAX,
            };
            (record.get("item").text().to_owned(), shard, work)
        })
        .collect()
}

/// Each `item-end` record of the JSON Lines `stdout` as `(<item>, <status>)`, in order.
pub(super) fn item_ends(stdout: &str) -> Vec<(String, String)> {
    (records(stdout, "item-end").into_iter().map(Json::parse))
        .map(|record| {
            (
                record.get("item").text().to_owned(),
                record.get("status").text().to_owned(),
            )
        })
        .collect()
}

/// A plan of `sr ci` on one shard, the run of that shard, and one `sr ci`. Each runs in a store of its
/// own, after the arguments `set`. The plan file is `plan.jsonl` beside the workspace. Gives the JSON Lines of the
/// plan, of the shard, and of `sr ci`, and the exit code of `sr ci`. The plan exits 0. The plan job and the shard
/// together give each diagnostic of `sr ci`, each as often, and the shard gives its exit code. The jobs of a
/// partitioned run have no order among them, so the comparison sorts the diagnostics by their text.
pub(super) fn partitioned(scratch: &Scratch, set: &[&str]) -> ([String; 3], Option<i32>) {
    let sr = |store: &str, args: &[&str]| scratch.sr_in(store, &[set, args].concat());
    let (code, planned) = sr("plan", &["ci", "--plan", "--format", "json"]);
    assert_eq!(code, Some(0), "{planned}");
    let file = scratch.0.parent().unwrap().join("plan.jsonl");
    fs::write(&file, &planned).unwrap();
    let file = file.to_str().unwrap();
    let (code, shard) = sr(
        "shard",
        &["ci", "--partition", "1/1", "--plan-file", file, "--format", "json"],
    );
    let (whole_code, whole) = sr("whole", &["ci", "--format", "json"]);
    // The text of each diagnostic of the JSON Lines `jobs`, sorted.
    let sorted = |jobs: &[&str]| {
        let mut texts: Vec<String> = (jobs.iter())
            .flat_map(|stdout| diagnostics_of(stdout))
            .map(|diagnostic| format!("{diagnostic:?}"))
            .collect();
        texts.sort();
        texts
    };
    assert_eq!(sorted(&[&planned, &shard]), sorted(&[&whole]));
    assert_eq!(code, whole_code);
    ([planned, shard, whole], code)
}
