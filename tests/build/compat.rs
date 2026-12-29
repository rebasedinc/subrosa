//! The compatibility of a build with Cargo, the files that it serves, and the programs that the tracer enters or not.

use super::Scratch;
use super::await_file;
use super::bounded;
use super::exit_of;
use super::json::Json;
use super::manifest;
use super::pinned;
use super::summary;
#[cfg(unix)]
use super::tag;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;

/// Contract: each process that `sr` starts takes the default action of `SIGINT`, `SIGTERM`, and `SIGHUP`, also when
/// the parent of `sr` ignores them, as a shell ignores `SIGINT` for a job in its background. Nextest gives each test
/// the same. Catches a case that inherits the ignored signal, so that a test that ends its child with it waits
/// forever. Oracle: POSIX, by hand. An empty trap of `sh` makes a signal ignored, an ignored signal stays ignored
/// through exec, and `signal` gives the action before the call.
#[cfg(unix)]
#[test]
fn a_case_takes_the_default_action_of_an_interrupt_that_the_parent_of_sr_ignores() {
    let scratch = Scratch::new("ignored");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.actions]\nkind = \"test\"\npath = \"tests/actions.rs\"\n",
    );
    // The case gives each signal its default action, and asserts the action that each one had before.
    let signals = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];
    let case = format!(
        "unsafe extern \"C\" {{\n    fn signal(signal: i32, action: usize) -> usize;\n}}\n\n#[test]\nfn defaults() {{\n    \
         let actions = {signals:?}.map(|number| unsafe {{ signal(number, {default}) }});\n    \
         assert_eq!(actions, [{default}; 3]);\n}}\n",
        default = libc::SIG_DFL,
    );
    scratch.write("util/tests/actions.rs", &case);
    let sr = scratch.command(&["test", "crate:actions"]);
    let mut shell = Command::new("sh");
    shell.args(["-c", "trap '' INT TERM HUP; exec \"$0\" \"$@\""]);
    shell.arg(sr.get_program()).args(sr.get_args()).env_clear();
    (shell.current_dir(sr.get_current_dir().unwrap()))
        .envs(sr.get_envs().filter_map(|(name, value)| Some((name, value?))));
    let output = bounded(&mut shell);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stderr.ends_with(" · 1 test passed\n"), "{stderr}");
}

/// Contract (`sys::fs::lock_interrupts`): a build runs when the parent of `sr` ignores `SIGUSR2`, as `perf record` does
/// for the command that it measures. An ignored signal has no handler, so subrosa takes the signal for its lock waits.
/// Catches a refusal of each action but the default one (SR5002). Oracle: POSIX, by hand. An empty trap of `sh` makes
/// a signal ignored, and an ignored signal stays ignored through exec.
#[cfg(unix)]
#[test]
fn a_build_runs_when_the_parent_of_sr_ignores_the_signal_of_its_lock_waits() {
    let scratch = Scratch::new("ignored-usr2");
    let sr = scratch.command(&["build"]);
    let mut shell = Command::new("sh");
    shell.args(["-c", "trap '' USR2; exec \"$0\" \"$@\""]);
    shell.arg(sr.get_program()).args(sr.get_args()).env_clear();
    (shell.current_dir(sr.get_current_dir().unwrap()))
        .envs(sr.get_envs().filter_map(|(name, value)| Some((name, value?))));
    let output = bounded(&mut shell);
    assert_eq!(
        (output.status.code(), summary(&output)),
        (Some(0), "profile=dev · 2 compiled, 0 reused\n".to_owned()),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Contract: a command of one build of `sr` works while the admission service of another build
/// runs, as after an upgrade of `sr` while the old service runs under an editor. Catches a client that starts its custody
/// service, which on Windows copies the program of the helpers, on its reader thread of 64 KiB. A debug build on Windows
/// overflowed that stack at once (0xC00000FD, 2026-11-17). Oracle: the written contract. A build script that waits until
/// it removes `go` keeps the service of this build alive, and a removed file is no input of its run.
/// The build script holds one CPU slot, and the other build needs another. Its own machine keeps both slots
/// available.
#[test]
fn own_machine_a_command_of_another_build_works_beside_the_admission_service_of_this_one() {
    let scratch = Scratch::new("other-build");
    let base = scratch.0.parent().unwrap().to_path_buf();
    let (go, started, log) = (base.join("go"), base.join("started"), base.join("held.log"));
    let script = format!(
        "fn main() {{\n    std::fs::write({started:?}, \"\").unwrap();\n    \
         let start = std::time::Instant::now();\n    while std::fs::remove_file({go:?}).is_err() {{\n        assert!(start.elapsed().as_secs() < 300, \"the test did not release the fixture\");\n        \
         std::thread::sleep(std::time::Duration::from_millis(10));\n    }}\n}}\n"
    );
    scratch.write("util/build.rs", &script);
    let mut held = (scratch.command(&["build"]).stdout(Stdio::null()))
        .stderr(fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    await_file(&started, &mut held, &log);
    let project = Scratch::new("other-build-project");
    let mut command = run_by(&other_build(&scratch, 1), &project.command(&["build"]));
    let output = bounded(&mut command);
    fs::write(&go, "").unwrap();
    let ended = exit_of(held, "the build that keeps the service of this build");
    assert_eq!(
        (output.status.code(), summary(&output)),
        (Some(0), "profile=dev · 2 compiled, 0 reused\n".to_owned()),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(ended.success(), "{}", fs::read_to_string(&log).unwrap());
}

/// A copy of this `sr` with a time that is `hours` older, beside the workspace of `scratch`. It is another build, because
/// its digest of the build (`store::build`) differs.
fn other_build(scratch: &Scratch, hours: u64) -> PathBuf {
    let other = scratch
        .0
        .with_file_name(format!("sr-other-{hours}{}", std::env::consts::EXE_SUFFIX));
    fs::copy(crate::support::executable(), &other).unwrap();
    let older = std::time::SystemTime::now() - std::time::Duration::from_secs(3600 * hours);
    (fs::File::options().write(true).open(&other).unwrap())
        .set_modified(older)
        .unwrap();
    other
}

/// The command `sr` with the program `program`.
fn run_by(program: &Path, sr: &Command) -> Command {
    let mut command = Command::new(program);
    (command.args(sr.get_args()).env_clear()).current_dir(sr.get_current_dir().unwrap());
    command.envs(sr.get_envs().filter_map(|(name, value)| Some((name, value?))));
    command
}

/// Contract (`rt::helper_program`): the first commands of several builds of `sr` work when they start at the same time,
/// as after an upgrade of `sr` beside an editor. Catches a command that replaces or removes the program of the helpers
/// that another command is about to start. On 16 CPUs, 60 of 80 such commands failed with SR2002 (os error 2 or 5,
/// 2026-12-26). Oracle: the written contract.
#[cfg(windows)]
#[test]
fn own_machine_the_first_commands_of_four_builds_start_at_the_same_time() {
    let scratch = Scratch::new("four-builds");
    let programs = [1, 2, 3, 4].map(|hours| other_build(&scratch, hours));
    let projects: Vec<_> = (0..8).map(|n| Scratch::new(&format!("four-builds-{n}"))).collect();
    let log = |project: &Scratch| project.0.with_file_name("plan.log");
    let running: Vec<_> = (projects.iter().zip(programs.iter().cycle()))
        .map(|(project, program)| {
            (run_by(program, &project.command(&["build", "--plan"])).stdout(Stdio::null()))
                .stderr(fs::File::create(log(project)).unwrap())
                .spawn()
                .unwrap()
        })
        .collect();
    let ended: Vec<_> = running
        .into_iter()
        .map(|child| exit_of(child, "a first command"))
        .collect();
    for (project, status) in projects.iter().zip(ended) {
        assert_eq!(status.code(), Some(0), "{}", fs::read_to_string(log(project)).unwrap());
    }
}

/// Contract (`view::cargo::serve`): `$CARGO` works in a build script as under Cargo. subrosa answers each question about the
/// project. The Cargo of the toolchain takes each other command, also after the script removes the variables of Cargo and
/// of rustup, as the builder of RISC Zero does: a nested build, and a question about a package that is no member, by its
/// manifest or by its directory. As the builder of Polkadot does, the script copies the package and the lock of the
/// project, and Cargo updates that lock. The build warns for the nested build, once, and an unchanged build runs no
/// script. An edit of the nested package runs the script again. A script that fails shows the text of Cargo in SR5009.
/// Catches a refused command, an answer about the project in place of the nested package, a served lock whose copy Cargo
/// cannot write, a stale nested result, and a nested build that repeats with no change. Oracle: the fixture, by hand, and
/// the text of the pinned Cargo for a manifest that does not exist.
#[test]
fn a_build_script_builds_with_cargo() {
    let scratch = Scratch::new("cargo");
    scratch.write(
        "guest/Cargo.toml",
        "[package]\nname = \"guest\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    );
    let guest = |says: &str| {
        scratch.write(
            "guest/src/main.rs",
            &format!("fn main() {{\n    print!(\"{says}\");\n}}\n"),
        )
    };
    scratch.write(
        "util/src/lib.rs",
        "pub fn greet() -> &'static str {\n    env!(\"GUEST\")\n}\n",
    );
    let script = r##"fn cargo(dir: &str, args: &[&str]) -> String {
    let mut command = std::process::Command::new(std::env::var_os("CARGO").unwrap());
    command.args(args).current_dir(dir).env_remove("CARGO").env_remove("RUSTUP_TOOLCHAIN");
    let output = command.output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

fn main() {
    let question = ["metadata", "--no-deps", "--format-version", "1"];
    let manifest = ["--manifest-path", "../guest/Cargo.toml"];
    assert!(cargo(".", &question).contains(r#""name":"util""#));
    let answer = cargo(".", &[&question[..], &manifest].concat());
    assert!(answer.contains(r#""name":"guest""#));
    assert_eq!(cargo("../guest/src", &question), answer);
    let out = std::env::var("OUT_DIR").unwrap();
    std::fs::create_dir(format!("{out}/src")).unwrap();
    std::fs::copy("../guest/src/main.rs", format!("{out}/src/main.rs")).unwrap();
    std::fs::copy("../guest/Cargo.toml", format!("{out}/Cargo.toml")).unwrap();
    std::fs::copy("../Cargo.lock", format!("{out}/Cargo.lock")).unwrap();
    println!("cargo::rustc-env=GUEST={}", cargo(&out, &["run"]));
}
"##;
    scratch.write("util/build.rs", script);
    let build = |reused: bool, says: &str| {
        let output = scratch.sr(&["build", "--format", "json"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        let warnings: Vec<_> = stdout.lines().filter(|line| line.contains("\"SR5011\"")).collect();
        assert_eq!(warnings.len(), 1, "{stdout}");
        assert_eq!(Json::parse(warnings[0]).get("reused"), &Json::Bool(reused), "{stdout}");
        assert_eq!(
            String::from_utf8(scratch.sr(&["run"]).stdout).unwrap(),
            format!("{says}\n")
        );
    };
    guest("one");
    build(false, "one");
    build(true, "one");
    guest("two");
    build(false, "two");
    scratch.write(
        "util/build.rs",
        &script.replace("../guest/Cargo.toml", "../none/Cargo.toml"),
    );
    let output = scratch.sr(&["build"]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    for text in ["error[SR5009]", "manifest path `../none/Cargo.toml` does not exist"] {
        assert!(stderr.contains(text), "{stderr}");
    }
}

/// Contract: proc macros obtain workspace roots through `$CARGO metadata --no-deps`, as `sqlx::query!` does. They read
/// `.sqlx/query.json` there. A change of the file compiles the crate that expands the macro again. So does a new
/// version of another member, which changes the answer, and `sr why rebuild` names the answer. A change that the
/// answer does not name, of a source or of the lints of a member, compiles that member alone. A second worktree
/// compiles `app` itself, because the macro starts `$CARGO` with its whole environment, which holds the path of its
/// worktree, and reuses each other result. In JSON, the build that compiles `app` again gives one `asked` record for
/// its question: the package and the version of `app`, the action `compile`, and the query. Catches unkeyed answers
/// causing stale compiles (cargo-rail#20), whole-facts keys rebuilding on unrelated workspace changes, undecodable
/// keys losing trace questions, and an `asked` record with the action or the version of another action. Oracle: the
/// fixture, the default version `0.0.0` of a native package with none, and the span form `Kind(key)`, by hand.
#[test]
fn an_answer_of_cargo_is_an_input() {
    let scratch = Scratch::new("metadata");
    let two = Scratch::new("metadata-two");
    for dir in [&scratch, &two] {
        dir.root(&["util", "app", "query"], "");
        dir.write(
            "query/subrosa.toml",
            "[package]\nname = \"query\"\n\n[crates.query]\nkind = \"proc-macro\"\n",
        );
        dir.write("query/src/lib.rs", include_str!("../fixtures/tracer/metadata.rs"));
        dir.write(
            "app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\nquery = true\n",
        );
        dir.write(
            "app/src/main.rs",
            "query::query!();\n\nfn main() {\n    println!(\"{TYPE}\");\n}\n",
        );
        dir.write(".sqlx/query.json", "Int4");
    }
    let build = |compiled: &str| assert_eq!(summary(&scratch.sr(&["build"])), format!("profile=dev · {compiled}\n"));
    let run = |expected: &str| {
        let output = scratch.sr(&["run"]);
        assert_eq!(String::from_utf8_lossy(&output.stdout), format!("{expected}\n"));
    };
    // The trace names each query that runs by its key, and the key of an answer holds how the run observed it.
    let trace = scratch.0.with_extension("trace.json");
    let cold = scratch.sr(&["--trace", trace.to_str().unwrap(), "build"]);
    assert_eq!(summary(&cold), "profile=dev · 3 compiled, 0 reused\n");
    let spans = fs::read_to_string(&trace).unwrap();
    fs::remove_file(&trace).unwrap();
    assert!(
        spans.contains(r#"Answer, \"cargo metadata --format-version 1 --no-deps in app\"))"#),
        "{spans}"
    );
    run("Int4");
    scratch.write(".sqlx/query.json", "Int8");
    assert_eq!(
        asked_records(&scratch.sr(&["build", "--format", "json"])),
        [
            r#"{"type":"asked","package":"app","version":"0.0.0","action":"compile","query":"cargo metadata --format-version 1 --no-deps in app"}"#,
            r#"{"type":"build","profile":"dev","compiled":1,"reused":2,"failed":[]}"#,
        ]
    );
    run("Int8");
    scratch.write("util/subrosa.toml", "[package]\nname = \"util\"\nversion = \"0.2.0\"\n");
    build("2 compiled, 1 reused");
    let why = scratch.sr(&["why", "rebuild", "app"]);
    let why = String::from_utf8_lossy(&why.stdout);
    assert!(
        why.contains("the answer of `cargo metadata --format-version 1 --no-deps in app` changed"),
        "{why}"
    );
    scratch.write("util/src/lib.rs", "pub fn greet() -> &'static str {\n    \"hey\"\n}\n");
    build("1 compiled, 2 reused");
    // The lints of a member are in the facts, and in no answer of Cargo.
    let util = "[package]\nname = \"util\"\nversion = \"0.2.0\"\n\n[lints]\ndead_code = \"allow\"\n";
    scratch.write("util/subrosa.toml", util);
    build("1 compiled, 2 reused");
    two.write(".sqlx/query.json", "Int8");
    two.write("util/subrosa.toml", util);
    two.write("util/src/lib.rs", "pub fn greet() -> &'static str {\n    \"hey\"\n}\n");
    let worktree = scratch.command(&["build"]).current_dir(&two.0).output().unwrap();
    assert_eq!(summary(&worktree), "profile=dev · 1 compiled, 2 reused\n");
}

/// Contract: a compile whose proc macro reads no environment gives its result to each worktree, also when the macro has
/// code that reads one (Linux with glibc). The environment holds the path of the worktree. So a compile whose macro lists
/// it, changes it, or starts a process compiles again in a second worktree. Catches each result kept in one worktree for
/// the import of `environ` alone, as for `num_enum` and `borsh`, and a listing that the tracer does not see. Also catches a
/// macro that does not find a variable that it set, and one whose child gets another environment. Oracle: the cases of
/// the macro, by hand.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn a_proc_macro_that_reads_no_environment_shares_its_result() {
    let library = r#"use std::{env, os::unix::process::CommandExt, process::Command};

#[proc_macro]
pub fn case(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let set = || env::vars_os().any(|(name, value)| name == "CASE" && value == "set");
    assert!(match input.to_string().as_str() {
        "lists" => !set(),
        "changes" => {
            unsafe { env::set_var("CASE", "set") };
            set()
        }
        "starts" => {
            let mut shell = Command::new("sh");
            // The closure makes std copy the process and write the new environment into its variable.
            unsafe { shell.pre_exec(|| Ok(())) };
            shell.args(["-c", "test $CASE = set"]).env("CASE", "set").status().unwrap().success()
        }
        _ => true,
    });
    proc_macro::TokenStream::new()
}
"#;
    let worktrees = [Scratch::new("environ"), Scratch::new("environ-two")];
    let cases = ["quiet", "lists", "changes", "starts"];
    for dir in &worktrees {
        dir.root(&["mac", "quiet", "lists", "changes", "starts"], "");
        dir.write(
            "mac/subrosa.toml",
            "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
        );
        dir.write("mac/src/lib.rs", library);
        for case in cases {
            let manifest = format!("[package]\nname = \"{case}\"\n\n[deps]\nmac = true\n");
            dir.write(&format!("{case}/subrosa.toml"), &manifest);
            dir.write(&format!("{case}/src/lib.rs"), &format!("mac::case!({case});\n"));
        }
    }
    let [one, two] = worktrees.each_ref();
    assert_eq!(summary(&one.sr(&["build"])), "profile=dev · 5 compiled, 0 reused\n");
    let second = one.command(&["build"]).current_dir(&two.0).output().unwrap();
    assert_eq!(summary(&second), "profile=dev · 3 compiled, 2 reused\n");
}

/// Contract: proc macros read package `Cargo.toml` and workspace `Cargo.lock` located through `$CARGO locate-project
/// --workspace`. Like `proc-macro-crate`, they receive generated files even beside stale manifests. A new member
/// changes both files, so it compiles the crate that expands the macro again, and `sr why rebuild` names the file. In
/// JSON that build gives an `asked` record for each file that subrosa served and for the query. A change that no
/// served file holds compiles that member alone. A second worktree compiles `app` itself, because the macro starts
/// `$CARGO` with its whole environment, which holds the path of its worktree, and reuses each other result. Catches
/// missing served files, causing stale-manifest or absent-file reads. Catches unkeyed served files, and root packages
/// with members served without `[workspace]`. Also catches an `asked` record that names a served file as a query.
/// Oracle: the fixture and `tracer/manifest.rs`, by hand.
#[test]
fn a_proc_macro_reads_the_cargo_files_of_sr() {
    let scratch = Scratch::new("served");
    let two = Scratch::new("served-two");
    let pin = pinned::channel();
    // The root is a package with no crate beside its members, so its served `Cargo.toml` holds both.
    let root = |members: &str| {
        format!(
            "[package]\nname = \"root\"\n\n[workspace]\nmembers = [{members}]\n\n[toolchain]\nchannel = \"{pin}\"\n"
        )
    };
    for dir in [&scratch, &two] {
        dir.write("subrosa.toml", &root("\"util\", \"app\", \"mac\""));
        dir.write(
            "mac/subrosa.toml",
            "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
        );
        dir.write("mac/src/lib.rs", include_str!("../fixtures/tracer/manifest.rs"));
        dir.write(
            "app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\nmac = true\nhelper = { package = \"util\" }\n",
        );
        dir.write(
            "app/Cargo.toml",
            "[package]\nname = \"app\"\n\n[dependencies]\nutil = { path = \"../util\" }\n",
        );
        dir.write(
            "app/src/main.rs",
            "mac::crate_name!();\n\nfn main() {\n    println!(\"{NAME} {PACKAGES}\");\n}\n",
        );
    }
    let build = |compiled: &str| assert_eq!(summary(&scratch.sr(&["build"])), format!("profile=dev · {compiled}\n"));
    let run = |expected: &str| {
        assert_eq!(
            String::from_utf8_lossy(&scratch.sr(&["run"]).stdout),
            format!("{expected}\n")
        )
    };
    build("3 compiled, 0 reused");
    run("helper app,mac,root,util");
    let extra = |dir: &Scratch| {
        dir.write("subrosa.toml", &root("\"util\", \"app\", \"mac\", \"extra\""));
        dir.write("extra/subrosa.toml", "[package]\nname = \"extra\"\n");
        dir.write("extra/src/lib.rs", "");
    };
    extra(&scratch);
    let asked = |what: &str| {
        format!("{{\"type\":\"asked\",\"package\":\"app\",\"version\":\"0.0.0\",\"action\":\"compile\",{what}}}")
    };
    assert_eq!(
        asked_records(&scratch.sr(&["build", "--format", "json"])),
        [
            asked(r#""file":"Cargo.lock""#),
            asked(r#""file":"Cargo.toml""#),
            asked(r#""file":"app/Cargo.toml""#),
            asked(r#""query":"cargo locate-project --workspace --message-format plain""#),
            r#"{"type":"build","profile":"dev","compiled":2,"reused":2,"failed":[]}"#.to_owned(),
        ]
    );
    let why = scratch.sr(&["why", "rebuild", "app"]);
    let why = String::from_utf8_lossy(&why.stdout);
    assert!(why.contains("the file `Cargo.lock` changed"), "{why}");
    run("helper app,extra,mac,root,util");
    scratch.write("extra/src/lib.rs", "pub fn extra() {}\n");
    build("1 compiled, 3 reused");
    extra(&two);
    two.write("extra/src/lib.rs", "pub fn extra() {}\n");
    let worktree = scratch.command(&["build"]).current_dir(&two.0).output().unwrap();
    assert_eq!(summary(&worktree), "profile=dev · 1 compiled, 3 reused\n");
}

/// A Windows generator that requests permission to set a manifest timestamp must receive the workspace file.
/// Redirecting that open changes or denies access to the shared Cargo view.
/// The fixture sets the expected saved manifest text. Redirecting a metadata writer would read a different
/// file.
#[cfg(windows)]
#[test]
fn a_metadata_writer_opens_the_workspace_manifest() {
    let scratch = Scratch::new("write-manifest-time");
    scratch.write("app/Cargo.toml", "# saved manifest\n");
    scratch.write(
        "app/build.rs",
        r##"use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use std::time::{Duration, UNIX_EPOCH};
fn main() {
    let mut file = std::fs::File::options().access_mode(0x101).open("Cargo.toml").unwrap();
    let mut text = String::new();
    file.read_to_string(&mut text).unwrap();
    assert_eq!(text, "# saved manifest\n");
    file.set_modified(UNIX_EPOCH + Duration::from_secs(1_600_000_000)).unwrap();
}
"##,
    );
    let output = scratch.sr(&["check", "-p", "app"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        fs::metadata(scratch.0.join("app/Cargo.toml"))
            .unwrap()
            .modified()
            .unwrap(),
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000)
    );
}

/// A generator can read a saved Cargo manifest through an open that also permits writes.
/// The next build must use the new bytes when the user edits that manifest.
/// The fixture writes `first` and then `other` to the saved manifest. The program must print the word it reads
/// on each build.
#[test]
fn a_writable_manifest_read_tracks_the_saved_bytes() {
    let scratch = Scratch::new("read-saved-manifest");
    scratch.write(
        "app/build.rs",
        r#"use std::io::Read;
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let mut options = std::fs::File::options();
    #[cfg(unix)]
    options.read(true).write(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::access_mode(&mut options, 0x101);
    let mut header = [0; 8];
    std::fs::File::open("Cargo.toml").unwrap().read_exact(&mut header).unwrap();
    assert_eq!(&header, b"[package");
    let mut file = options.open("Cargo.toml").unwrap();
    let mut word = [0; 5];
    file.read_exact(&mut word).unwrap();
    println!("cargo:rustc-env=WORD={}", std::str::from_utf8(&word).unwrap());
}
"#,
    );
    scratch.write("app/src/main.rs", "fn main() { println!(\"{}\", env!(\"WORD\")); }\n");
    for word in ["first", "other"] {
        scratch.write("app/Cargo.toml", word);
        let output = scratch.sr(&["run", "-p", "app"]);
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(String::from_utf8(output.stdout).unwrap(), format!("{word}\n"));
    }
}

/// The `asked` records of the JSON output `output` of a build, then its `build` record.
fn asked_records(output: &std::process::Output) -> Vec<String> {
    (String::from_utf8_lossy(&output.stdout).lines())
        .filter(|line| line.starts_with(r#"{"type":"asked""#) || line.starts_with(r#"{"type":"build""#))
        .map(str::to_owned)
        .collect()
}

/// Contract: view facts and generated Cargo files share one read-only store directory, `views-v1/<name>`. The first
/// operation publishes it. Operations reusing stored views write no Cargo files. Their private directories hold stored
/// facts, and their tracers serve stored files. Each file there has one flat name: the directory `a%pp` of `app`
/// gives `a%25pp%2FCargo.toml`. `views-v1/<name>.last` names the last view that the workspace published. An edit of a
/// member manifest gives a new directory with the new text and each other file, which it takes from the last view. A
/// Cargo file above the root is no served file, so a new member compiles alone. Catches per-operation rendering,
/// serving from incorrect directories, shared names for different views, unescaped `%` in flat names, a last view
/// under another name, a new view that loses the files that did not change, and `/Cargo.toml` taken as the served file
/// of the root. Oracle: the entries of the store and of the private directory, the served `Cargo.toml` of `app`, and
/// the five Cargo files of the workspace, by hand.
#[test]
fn an_operation_serves_the_cargo_files_of_its_view_from_the_store() {
    let scratch = Scratch::new("view-store");
    let root = manifest(&["util", "a%pp", "mac"], "");
    scratch.write("subrosa.toml", &root);
    scratch.write(
        "mac/subrosa.toml",
        "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
    );
    scratch.write("mac/src/lib.rs", include_str!("../fixtures/tracer/view.rs"));
    let app = |line: &str| {
        format!("[package]\nname = \"app\"\n{line}\n[deps]\nmac = true\nhelper = {{ package = \"util\" }}\n")
    };
    fs::remove_dir_all(scratch.0.join("app")).unwrap();
    scratch.write("a%pp/subrosa.toml", &app(""));
    // A stale manifest beside `subrosa.toml`, which a tracer that serves no file gives the macro.
    scratch.write("a%pp/Cargo.toml", "[package]\nname = \"stale\"\n");
    let main = |line: &str| format!("mac::seen!();\n{line}\nfn main() {{\n    print!(\"{{SEEN}}\");\n}}\n");
    scratch.write("a%pp/src/main.rs", &main(""));
    let served = |line: &str| {
        format!(
            "[package]\nname = \"app\"\nedition = \"2024\"\n{line}build = false\npublish = false\nautolib = false\n\
             autobins = false\nautoexamples = false\nautotests = false\nautobenches = false\n\n[[bin]]\n\
             name = \"app\"\npath = \"src/main.rs\"\nbench = false\n\n[dependencies]\n\
             helper = {{ version = \"0.0.0\", path = \"../util\", package = \"util\" }}\n\
             mac = {{ version = \"0.0.0\", path = \"../mac\" }}\n"
        )
    };
    let views = scratch.0.join("store/views-v1");
    let listed = || {
        // Each directory of a view, which leaves out the name of the last view of the workspace.
        let entries = fs::read_dir(&views).unwrap().map(Result::unwrap);
        let names = entries
            .filter(|view| view.file_type().unwrap().is_dir())
            .map(|view| view.file_name());
        let mut names: Vec<String> = names.map(|name| name.into_string().unwrap()).collect();
        names.sort();
        (names, fs::metadata(&views).unwrap().modified().unwrap())
    };
    // Whether the served `Cargo.toml` of `app` is read-only, and its text, in each view of `names` that is not `known`.
    let manifests = |names: &[String], known: &[String]| -> Vec<(bool, String)> {
        (names.iter().filter(|name| !known.contains(name)))
            .map(|name| views.join(name).join("cargo/a%25pp%2FCargo.toml"))
            .map(|path| {
                (
                    fs::metadata(&path).unwrap().permissions().readonly(),
                    fs::read_to_string(&path).unwrap(),
                )
            })
            .collect()
    };
    // The one file beside the views: the name of the last view, in `<name>.last` with 32 hex digits.
    let last = || {
        let entries = fs::read_dir(&views).unwrap().map(Result::unwrap);
        let files: Vec<(String, String)> = (entries.filter(|entry| entry.file_type().unwrap().is_file()))
            .map(|entry| {
                (
                    entry.file_name().into_string().unwrap(),
                    fs::read_to_string(entry.path()).unwrap(),
                )
            })
            .collect();
        let [(name, view)] = &files[..] else {
            panic!("{files:?}");
        };
        let stem = name.strip_suffix(".last").unwrap_or_default();
        assert!(
            stem.len() == 32 && stem.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "{name}"
        );
        view.clone()
    };
    let build = |compiled: &str| assert_eq!(summary(&scratch.sr(&["build"])), format!("profile=dev · {compiled}\n"));
    let run = || String::from_utf8(scratch.sr(&["run"]).stdout).unwrap();
    build("3 compiled, 0 reused");
    let first = listed();
    assert_eq!(manifests(&first.0, &[]), [(true, served(""))]);
    assert_eq!(last(), first.0[0]);
    assert_eq!(run(), format!("false true\n{}", served("")));
    // An edit of a source keeps the view, so its compile writes no Cargo file.
    scratch.write("a%pp/src/main.rs", &main("// An edit.\n"));
    build("1 compiled, 2 reused");
    assert_eq!(listed(), first);
    assert_eq!(run(), format!("false true\n{}", served("")));
    let line = "description = \"seen\"\n";
    scratch.write("a%pp/subrosa.toml", &app(line));
    build("1 compiled, 2 reused");
    let now = listed().0;
    assert_eq!(manifests(&now, &first.0), [(true, served(line))]);
    let new = now.iter().find(|name| !first.0.contains(name)).unwrap();
    assert_eq!(&last(), new);
    let mut cargo: Vec<String> = (fs::read_dir(views.join(new).join("cargo")).unwrap())
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    cargo.sort();
    let flat = [
        "Cargo.lock",
        "Cargo.toml",
        "a%25pp%2FCargo.toml",
        "mac%2FCargo.toml",
        "util%2FCargo.toml",
    ];
    assert_eq!(cargo, flat);
    assert_eq!(run(), format!("false true\n{}", served(line)));
    // The macro examines `/Cargo.toml`, and reads no served file that a new member changes.
    scratch.write("subrosa.toml", &root.replace("\"mac\"]", "\"mac\", \"extra\"]"));
    scratch.write("extra/subrosa.toml", "[package]\nname = \"extra\"\n");
    scratch.write("extra/src/lib.rs", "");
    build("1 compiled, 3 reused");
}

/// Contract: the served view of a workspace publishes on each host that holds
/// the workspace. A member directory `a:b`, which Windows cannot hold, builds on Unix and gets its served
/// `Cargo.toml`. Catches host rules applied to served views that fail builds with SR5002. Includes Linux members
/// differing only by case. Oracle: the served file in the store, by hand.
#[cfg(unix)]
#[test]
fn a_member_that_only_its_host_can_hold_gets_its_served_manifest() {
    let scratch = Scratch::new("view-host");
    let root = manifest(&["util", "app", "a:b"], "");
    scratch.write("subrosa.toml", &root);
    scratch.write("a:b/subrosa.toml", "[package]\nname = \"colon\"\n");
    scratch.write("a:b/build.rs", "fn main() {}\n");
    scratch.write("a:b/src/lib.rs", "");
    assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 5 compiled, 0 reused\n");
    let views = fs::read_dir(scratch.0.join("store/views-v1"))
        .unwrap()
        .map(Result::unwrap);
    let views = views.filter(|view| view.file_type().unwrap().is_dir());
    let served = views.map(|view| fs::read_to_string(view.path().join("cargo/a:b%2FCargo.toml")).unwrap());
    assert_eq!(
        served.collect::<Vec<_>>(),
        [
            "[package]\nname = \"colon\"\nedition = \"2024\"\nbuild = \"build.rs\"\npublish = false\nautolib = false\n\
          autobins = false\nautoexamples = false\nautotests = false\nautobenches = false\n\n[lib]\nname = \"colon\"\n\
          path = \"src/lib.rs\"\ncrate-type = [\"lib\"]\nbench = false\n"
        ]
    );
}

/// Contract: proc-macro-expanding compiles and build-script runs receive facts for
/// their own actions. Compiles name dependencies as code does, including renames, with this build's features. Omits
/// other-target dependencies and names the dependency closure. The run gives the features of its package, no edition,
/// and the build dependencies of its script. A compile that runs no build-time code gets no `RUST_BUILD_FACTS`,
/// because no key holds its path. The key holds each fact, so a change of another member, or of a record of the lock
/// outside the closure, runs no reader again. Catches package names replacing code names, other-target dependencies,
/// and unkeyed facts. Catches readers rerunning for unrelated fact changes. Catches facts supplied to untraced
/// compiles, whose outputs retain operation paths. Oracle: the fixture, by hand, and `rustc -vV` for the host.
#[test]
fn build_time_code_reads_the_facts_of_its_action() {
    let scratch = Scratch::new("facts");
    let pin = pinned::channel();
    let root =
        format!("[workspace]\nmembers = [\"util\", \"app\", \"mac\", \"extra\"]\n\n[toolchain]\nchannel = \"{pin}\"\n");
    scratch.write("subrosa.toml", &root);
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[features]\nloud = []\n",
    );
    scratch.write(
        "util/build.rs",
        "fn main() {\n    let facts = std::fs::read_to_string(std::env::var(\"RUST_BUILD_FACTS\").unwrap()).unwrap();\n    \
         println!(\"cargo::rustc-env=FACTS={facts}\");\n}\n",
    );
    scratch.write(
        "util/src/lib.rs",
        "pub const FACTS: &str = env!(\"FACTS\");\npub const OWN: Option<&str> = option_env!(\"RUST_BUILD_FACTS\");\n",
    );
    scratch.write(
        "mac/subrosa.toml",
        "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
    );
    scratch.write("mac/src/lib.rs", include_str!("../fixtures/tracer/facts.rs"));
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nmac = true\nhelper = { package = \"util\", features = [\"loud\"] }\n\
         never = { package = \"extra\", when = \"cfg(target_os = \\\"none\\\")\" }\n",
    );
    scratch.write(
        "app/src/main.rs",
        "mac::facts!();\n\nfn main() {\n    println!(\"{FACTS}\\n{}\\n{}\", helper::FACTS, helper::OWN.unwrap_or(\"unset\"));\n}\n",
    );
    let extra = |version: &str| {
        format!("[package]\nname = \"extra\"\nversion = \"{version}\"\n\n[deps]\nv = {{ path = \"../vendor/v\" }}\n")
    };
    scratch.write("extra/subrosa.toml", &extra("0.1.0"));
    scratch.write("extra/src/lib.rs", "");
    let vendored = |version: &str| format!("[package]\nname = \"v\"\nversion = \"{version}\"\nedition = \"2021\"\n");
    scratch.write("vendor/v/Cargo.toml", &vendored("0.1.0"));
    scratch.write("vendor/v/src/lib.rs", "");
    let build = |compiled: &str| assert_eq!(summary(&scratch.sr(&["build"])), format!("profile=dev · {compiled}\n"));
    assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
    build("7 compiled, 0 reused");

    // The real path of the root, with no `\\?\` before the drive on Windows.
    let root = fs::canonicalize(&scratch.0).unwrap().display().to_string();
    let root = root.strip_prefix(r"\\?\").unwrap_or(&root);
    let dir = |name: &str| format!("{:?}", format!("{root}{}{name}", std::path::MAIN_SEPARATOR));
    let host = super::support::host();
    let head = format!(
        r#"{{"version":1,"root":{root:?},"target_dir":{},"package":"#,
        dir("target")
    );
    let compile = format!(
        r#"{head}{{"name":"app","version":"0.0.0","manifest_dir":{},"edition":"2024","rust_version":null}},"unit":{{"crate":"app","kind":"bin","target":"{host}","host":"{host}","features":[]}},"dependencies":[{{"name":"helper","package":"util","version":"0.0.0","source":null,"manifest_dir":{},"features":["loud"]}},{{"name":"mac","package":"mac","version":"0.0.0","source":null,"manifest_dir":{},"features":[]}}],"closure":["mac@0.0.0","util@0.0.0"]}}"#,
        dir("app"),
        dir("util"),
        dir("mac"),
    );
    let run = format!(
        r#"{head}{{"name":"util","version":"0.0.0","manifest_dir":{},"edition":null,"rust_version":null}},"unit":{{"crate":null,"kind":"custom-build","target":"{host}","host":"{host}","features":["loud"]}},"dependencies":[],"closure":[]}}"#,
        dir("util"),
    );
    let output = scratch.sr(&["run", "--package", "app"]);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{compile}\n{run}\nunset\n")
    );

    scratch.write("extra/subrosa.toml", &extra("0.2.0"));
    build("1 compiled, 6 reused");
    scratch.write("vendor/v/Cargo.toml", &vendored("0.2.0"));
    assert_eq!(
        summary(&scratch.sr(&["build"])),
        "Locked subrosa.lock: removed v 0.1 (path vendor/v) 0.1.0\nLocked subrosa.lock: added v 0.2 (path vendor/v) 0.2.0\n\
         profile=dev · 2 compiled, 5 reused\n"
    );
}

/// Contract (overview §9.4, decided 2026-10-23): path-package receipts use `receipts-v1/path/<workspace>-<digest of
/// its directory>` and store-record seals. Holds the directory and unit actions with unit IDs, build-script flags,
/// and observed-input digests. Uses the ledger without a walk. A member gets none. An edit of a member leaves the
/// receipt as it is, and writes it no more. An edit of a file of the package that its compile reads gives the same unit
/// another digest. Catches missing receipts, receipts for members, whole-build digests in package receipts, stale
/// first digests, and a build that writes each receipt again when one action ran.
/// Oracle: the layout of the store records, and the one compile of `v`, counted by hand.
#[test]
fn a_build_keeps_the_receipt_of_each_path_package() {
    use subrosa::digest::B3;
    let scratch = Scratch::new("path-receipt");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[deps]\nv = { path = \"../vendor/v\" }\n",
    );
    scratch.write(
        "vendor/v/Cargo.toml",
        "[package]\nname = \"v\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    scratch.write("vendor/v/src/lib.rs", "pub const V: u8 = 1;\n");
    // The one receipt: the unit ID of its one action, the digest of what it observed, and when it was written.
    let receipt = || {
        let built = scratch.sr(&["build"]);
        assert_eq!(built.status.code(), Some(0));
        let dir = scratch.0.join("store/receipts-v1/path");
        let files: Vec<PathBuf> = (fs::read_dir(&dir).unwrap())
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(files.len(), 1, "{files:?}");
        let record = fs::read(&files[0]).unwrap();
        let (head, rest) = record.split_at(10);
        let (body, seal) = rest.split_at(rest.len() - 32);
        assert_eq!((head, seal), (&b"sr-store\x06\x01"[..], &B3::of(body).as_bytes()[..]));
        let mut fixed = Vec::new();
        fixed.extend(8u64.to_le_bytes());
        fixed.extend(b"vendor/v");
        fixed.extend(1u64.to_le_bytes());
        assert_eq!((body.len(), &body[..24], body[56]), (89, &fixed[..], 0));
        let written = fs::metadata(&files[0]).unwrap().modified().unwrap();
        (body[24..56].to_vec(), body[57..].to_vec(), written)
    };
    let (unit, observed, written) = receipt();
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{}!\", util::greet());\n}\n",
    );
    assert_eq!(receipt(), (unit.clone(), observed.clone(), written));
    scratch.write("vendor/v/src/lib.rs", "pub const V: u8 = 2;\n");
    let (same, edited, _) = receipt();
    assert_eq!(same, unit);
    assert_ne!(edited, observed);
}

/// Contract (`src/sys/process/supervise.rs`): the supervisor of a static program of a test run gives the program its
/// entropy from the stream of its image, the BLAKE3 keyed XOF of its token under the key of the run, as the tracer
/// does, in the order of the takes. Its exec stops first, and the 16 bytes of `AT_RANDOM` take the start of the
/// stream. Then each system call `getrandom` takes the next bytes. Before `main`, glibc asks for 8 bytes with one
/// `getrandom`. So the program gets the 32 bytes of its two calls at offset 24, or at offset 16 from a C library that
/// asks for none. Its record then says that it read no realtime clock and requested no entropy that the stream did not
/// give. A read of `/dev/urandom` requests entropy. A child that its parent traces (`PTRACE_TRACEME`) cannot be seized
/// at its exec, so its image keeps the vDSO and `AT_RANDOM`, and the record says that it read the clock and requested
/// entropy. Catches a supervisor that lets `getrandom` go on, that leaves `AT_RANDOM` to the host, a stream of another
/// key or token, a stream that starts again at each take, a cursor that skips bytes, a record that marks the clock or
/// entropy of each static program, a random device that marks nothing, and a refused seize that marks nothing.
/// Oracle: `rscrypto::Blake3::keyed_xof`, and the fixture by hand.
#[cfg(target_os = "linux")]
#[test]
fn the_supervisor_gives_a_static_program_its_entropy_from_its_stream() {
    const RANDOM: &str = r#"unsafe extern "C" {
    fn getrandom(buffer: *mut u8, len: usize, flags: u32) -> isize;
    fn getauxval(kind: u64) -> *const [u8; 16];
    fn fork() -> i32;
    fn ptrace(request: i32, ...) -> i64;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("device") => {
            let mut device = std::fs::File::open("/dev/urandom").unwrap();
            std::io::Read::read_exact(&mut device, &mut [0; 8]).unwrap();
        }
        // The child stops at the end of its exec for its parent, which lets it go on with no tracer.
        Some("traced") => {
            let child = unsafe { fork() };
            if child == 0 {
                assert_eq!(unsafe { ptrace(0, 0, 0usize, 0usize) }, 0);
                let mut idle = std::process::Command::new(std::env::current_exe().unwrap());
                panic!("{}", std::os::unix::process::CommandExt::exec(idle.arg("idle")));
            }
            let mut status = 0;
            assert_eq!(unsafe { waitpid(child, &mut status, 0) }, child);
            assert_eq!(unsafe { ptrace(17, child, 0usize, 0usize) }, 0);
            assert_eq!((unsafe { waitpid(child, &mut status, 0) }, status), (child, 0));
        }
        Some("idle") => {}
        _ => {
            let mut bytes = unsafe { *getauxval(25) }.to_vec();
            for _ in 0..2 {
                let mut half = [0u8; 16];
                assert_eq!(unsafe { getrandom(half.as_mut_ptr(), 16, 0) }, 16);
                bytes.extend(half);
            }
            std::io::Write::write_all(&mut std::io::stdout(), &bytes).unwrap();
        }
    }
}
"#;
    let scratch = Scratch::new("random");
    let (source, program, records) = (
        scratch.0.join("random.rs"),
        scratch.0.join("random"),
        scratch.0.join("records"),
    );
    fs::write(&source, RANDOM).unwrap();
    fs::create_dir(&records).unwrap();
    let built = Command::new("rustc")
        .args(["--edition", "2024", "-C", "target-feature=+crt-static", "-o"])
        .args([&program, &source])
        .output()
        .unwrap();
    assert!(built.status.success(), "{built:?}");
    let key: [u8; 32] = std::array::from_fn(|at| u8::try_from(at * 7 % 256).unwrap());
    let hex = |bytes: &[u8]| bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    // The output of a run with the token `token` and the argument `arg`, and the clock and entropy flags of its record.
    let run = |token: &str, arg: &str| {
        let ran = Command::new(crate::support::executable())
            .arg("--sr-supervise")
            .arg(records.join(""))
            .arg(token)
            .args(["", ""])
            .arg(hex(&key))
            .arg("")
            .args([program.as_os_str(), "random".as_ref(), arg.as_ref()])
            .env_remove("LD_PRELOAD")
            .output()
            .unwrap();
        assert!(ran.status.success(), "{ran:?}");
        let record = fs::read(records.join(token)).unwrap();
        let flags = subrosa::format::trace::parse(&record).map(|record| (record.clock, record.entropy));
        (ran.stdout, flags)
    };
    let (given, flags) = run("0.3", "stream");
    let mut stream = [0; 56];
    rscrypto::Xof::squeeze(&mut rscrypto::Blake3::keyed_xof(&key, b"0.3"), &mut stream);
    assert!(
        given.get(..16) == Some(&stream[..16]) && [16, 24].iter().any(|&at| given[16..] == stream[at..at + 32]),
        "{given:?} {stream:?}"
    );
    assert_eq!(flags, Some((false, false)));
    assert_eq!(run("0.4", "device").1, Some((false, true)));
    assert_eq!(run("0.5", "traced").1, Some((true, true)));
}

/// A program that `PROGRAM` takes with no argument: it reads `../input.txt`, starts itself as a child that reads
/// `../second.txt`, and exits with 3. With `raw`, it opens `../third.txt` through a system call of its own. With
/// `orphan`, it exits with 3 at once, and leaves a process that then prints `../orphan.txt`. With `--cfg go`, it has
/// the note of a Go program.
#[cfg(target_os = "linux")]
const PROGRAM: &str = r#"use std::{env, fs, process::Command};

#[cfg(go)]
std::arch::global_asm!(
    ".pushsection .note.go.buildid, \"a\", @note",
    ".balign 4",
    ".long 4, 4, 4",
    ".byte 0x47, 0x6f, 0, 0",
    ".ascii \"note\"",
    ".popsection",
);

unsafe extern "C" {
    fn syscall(number: i64, ...) -> i64;
    fn fork() -> i32;
    fn getppid() -> i32;
    fn prctl(option: i32, ...) -> i32;
    fn close(fd: i32) -> i32;
    fn setsid() -> i32;
    fn clock_gettime(clock: i32, time: *mut i64) -> i32;
}

fn main() {
    match env::args().nth(1).as_deref() {
        Some("child") => drop(fs::read_to_string("../second.txt").unwrap()),
        Some("raw") => {
            let openat = if cfg!(target_arch = "x86_64") { 257 } else { 56 };
            assert!(unsafe { syscall(openat, -100, c"../third.txt".as_ptr(), 0) } >= 0);
            std::process::exit(3);
        }
        Some("calls") => {
            let openat = if cfg!(target_arch = "x86_64") { 257 } else { 56 };
            let at = |dir: i64, path: *const u8, flags: i64| unsafe { syscall(openat, dir, path, flags, 0o644) };
            let how = |path: &std::ffi::CStr, how: [u64; 3]| unsafe { syscall(437, -100, path.as_ptr(), how.as_ptr(), 24) };
            env::vars().for_each(|(name, value)| println!("{name}={value}"));
            fs::read(env::current_dir().unwrap().join("abs.txt")).unwrap();
            fs::hard_link("abs.txt", "linked").unwrap();
            fs::OpenOptions::new().append(true).open("append.txt").unwrap();
            at(-100, c"made".as_ptr().cast(), 0o100);
            how(c"how-read.txt", [0; 3]);
            how(c"how-write.txt", [0o101, 0o644, 0]);
            fs::metadata("link").unwrap_err();
            fs::symlink_metadata("link").unwrap();
            fs::metadata("loop").unwrap_err();
            fs::read("refused.txt").unwrap_err();
            fs::metadata("closed/x").unwrap_err();
            fs::read("closed/x").unwrap_err();
            let faccessat = if cfg!(target_arch = "x86_64") { 269 } else { 48 };
            assert!(unsafe { syscall(faccessat, -100, c"unread.txt".as_ptr(), 4) } < 0);
            assert!(unsafe { syscall(faccessat, -100, c"absent".as_ptr(), 0) } < 0);
            let directory = if cfg!(target_arch = "x86_64") { 0o200000 } else { 0o40000 };
            let dir = at(-100, c"dir".as_ptr().cast(), directory);
            at(dir, c"leaf".as_ptr().cast(), 0);
            at(-100, std::ptr::null(), 0);
            at(1000, c"closed".as_ptr().cast(), 0);
            fs::read("skip/hidden.txt").unwrap();
            #[repr(align(4096))]
            struct Pages([u8; 8192]);
            let mut pages = Box::new(Pages([0; 8192]));
            pages.0[4090..4103].copy_from_slice(b"crossing.txt\0");
            at(-100, pages.0[4090..].as_ptr(), 0);
            let mut long = Box::new(Pages([0; 8192]));
            long.0[100..4196].fill(b'a');
            at(-100, long.0[100..].as_ptr(), 0);
            std::os::unix::net::UnixStream::connect("sock").unwrap_err();
            std::net::TcpStream::connect("127.0.0.1:1").unwrap_err();
        }
        Some("undumpable") => {
            let entries = fs::read_dir(".").unwrap();
            assert_eq!(unsafe { prctl(4, 0, 0, 0, 0) }, 0);
            match env::args().nth(2).as_deref() {
                Some("list") => drop(entries.count()),
                _ => drop(fs::read(env::current_dir().unwrap().join("abs.txt"))),
            }
        }
        Some("busy") => {
            // Spends 300 ms of the CPU: clock 2 is the CPU time of the process.
            let mut time = [0i64; 2];
            while time[0] == 0 && time[1] < 300_000_000 {
                unsafe { clock_gettime(2, time.as_mut_ptr()) };
            }
        }
        Some("wait") => {
            println!("ready");
            drop(std::io::stdin().read_line(&mut String::new()));
        }
        Some("orphan") => {
            let parent = i32::try_from(std::process::id()).unwrap();
            if unsafe { fork() } == 0 {
                unsafe { setsid() };
                while unsafe { getppid() } == parent {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                println!("ready");
                unsafe { close(1) };
                drop(std::io::stdin().read_line(&mut String::new()));
                fs::read("dir/leaf").unwrap();
                return;
            }
            std::process::exit(3);
        }
        _ => {
            fs::read_to_string("../input.txt").unwrap();
            let child = Command::new(env::current_exe().unwrap()).arg("child").status().unwrap();
            assert!(child.success());
            std::process::exit(3);
        }
    }
}
"#;

/// A build script that runs `PROGRAM` with `ARGS`, and wants its exit code 3 and no output. With `LISTEN`, first
/// installs its own seccomp listener permitting every call. Processes then cannot take a second listener. It wants
/// each program of `DENIED` to fail to start for want of permission.
#[cfg(target_os = "linux")]
const RUNS: &str = r#"unsafe extern "C" {
    fn prctl(option: i32, ...) -> i32;
    fn syscall(number: i64, ...) -> i64;
}

#[repr(C)]
struct Filter(u16, u8, u8, u32);

#[repr(C)]
struct Program(u16, *const Filter);

fn main() {
    if LISTEN {
        let allow = [Filter(0x06, 0, 0, 0x7fff_0000)];
        let seccomp = if cfg!(target_arch = "x86_64") { 317 } else { 277 };
        unsafe {
            assert_eq!(prctl(38, 1, 0, 0, 0), 0);
            assert!(syscall(seccomp, 1, 8, &Program(1, allow.as_ptr())) >= 0);
        }
    }
    for denied in DENIED {
        let error = std::process::Command::new(denied).status().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    }
    let output = std::process::Command::new(PROGRAM).args(ARGS).output().unwrap();
    assert_eq!((output.status.code(), String::from_utf8(output.stdout).unwrap()), (Some(3), String::new()));
}
"#;

/// The events of the record at `path`, one after another, with no header and no frame: a record is a header of 24
/// bytes, then a frame for each event, which holds the bytes of the event in 4 bytes, the event, and zeros up to a
/// multiple of 4. The first frame with no length ends the events. A metadata event is `m`, its lookup in one byte,
/// the length of its reply in one byte, the reply, and the path. Its text here is `m<lookup>=<reply> <path>`. The
/// lookup is 8 for `stat`, 9 for `lstat`, 10 for `statx`, and 11 for `statx` with `AT_SYMLINK_NOFOLLOW`. The reply is
/// the error of a lookup that failed, which has four bytes, or `ok` for the fields of an entry.
#[cfg(target_os = "linux")]
fn record_events(path: &Path) -> String {
    let bytes = fs::read(path).unwrap();
    let (mut events, mut at) = (Vec::new(), 24);
    while let Some(word) = bytes.get(at..at + 4) {
        let len = usize::try_from(u32::from_le_bytes(word.try_into().unwrap())).unwrap();
        if len == 0 {
            break;
        }
        match &bytes[at + 4..at + 4 + len] {
            [b'm', lookup, size, rest @ ..] => {
                let (reply, path) = rest.split_at(usize::from(*size));
                let reply = match <[u8; 4]>::try_from(reply) {
                    Ok(error) => i32::from_le_bytes(error).to_string(),
                    Err(_) => "ok".to_owned(),
                };
                events.extend_from_slice(format!("m{lookup}={reply} ").as_bytes());
                events.extend_from_slice(path);
            }
            event => events.extend_from_slice(event),
        }
        at = (at + 4 + len).next_multiple_of(4);
    }
    String::from_utf8(events).unwrap()
}

/// Contract: a build script that starts `hostname`, as each script of Autoconf does, keeps its result, and the program
/// writes no error. On Ubuntu 26.04, AppArmor confines this program, and it cannot open the file of the tracer. Catches
/// the message of the loader, and a program with no record, whose script then runs again in each build. Oracle: the
/// fixture, by hand.
#[cfg(target_os = "linux")]
#[test]
fn a_script_that_starts_a_confined_program_keeps_its_result() {
    let scratch = Scratch::new("confined");
    let script = r#"fn main() {
    let name = std::process::Command::new("hostname").output().unwrap();
    assert!(name.status.success());
    assert_eq!(String::from_utf8(name.stderr).unwrap(), "");
}
"#;
    scratch.write("util/build.rs", script);
    for ran in [&["ran, because it has no earlier result"; 2][..], &[]] {
        assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
        assert_eq!(scratch.why_scripts_ran(), ran);
        scratch.write("app/src/main.rs", "fn main() {}\n");
    }
}

/// Contract (subrosa carries the tracer): on Linux, the tracer starts subrosa for a static program or a program with a
/// Go note, which it cannot enter. subrosa supervises the program through seccomp user notifications, and the program
/// gets its own exit code. The record holds the reads of direct system calls and of children, so an edit of such a
/// file runs the build script again. Each call keeps its name, its kind, its link following, and a refusal as the
/// tracer keeps it: R read, W write, K source of a hard link, S examined, A missing, N socket, Z end, D no search
/// right, U refused right. A path below a prefix of `SUBROSA_TRACE_SKIP`, and a call that fails before it opens, emit
/// no event. A program with the set-group-ID bit starts as it is. Its build script runs again. A program that may not
/// run fails to start. A process with its own listener gets no filter of subrosa, so its record has no end. subrosa
/// removes the variables of the trace before it starts the program. A leftover process becomes a child of the server
/// of the calls, which Yama (`ptrace_scope` 1) then lets read its memory. Catches a program that keys only itself, a
/// missed Go note, the tracer loaded into subrosa or the program, a missing or wrong event, a lost exit code, an
/// untracked child, a lost privilege, a completed record after a failed filter, and each failure that a step below
/// names. Oracle: the fixture, by hand. Each package runs `program` from a build script that wants its exit code 3 and
/// no output. `tool` and `gap` run the static program, `go` runs the Go program with `raw`, and `setgid` runs a
/// set-group-ID copy of it. `tool` also starts a copy that has no permission to run. Each package has three actions:
/// the compile of its build script, the run, and the compile of its library.
#[cfg(target_os = "linux")]
#[test]
fn programs_that_the_tracer_cannot_enter_run_under_sr() {
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};

    let scratch = Scratch::new("static");
    let bin = scratch.0.join("bin");
    let source = bin.join("program.rs");
    fs::create_dir_all(&bin).unwrap();
    fs::write(&source, PROGRAM).unwrap();
    let rustc = |args: &[&str], program: &str| {
        let built = Command::new("rustc")
            .args(["--edition", "2024"])
            .args(args)
            .arg("-o")
            .args([&bin.join(program), &source])
            .output()
            .unwrap();
        assert!(built.status.success(), "{built:?}");
        bin.join(program)
    };
    let program = rustc(&["-C", "target-feature=+crt-static"], "static");
    let go = rustc(&["--cfg", "go"], "go");
    let (setgid, denied) = (bin.join("setgid"), bin.join("denied"));
    for (copy, mode) in [(&setgid, 0o2755), (&denied, 0o644)] {
        fs::copy(&program, copy).unwrap();
        fs::set_permissions(copy, fs::Permissions::from_mode(mode)).unwrap();
    }
    let denied = format!("[{denied:?}]");
    let packages = [
        ("tool", &program, "[]", false, denied.as_str()),
        ("gap", &program, "[]", true, "[]"),
        ("go", &go, "[\"raw\"]", false, "[]"),
        ("setgid", &setgid, "[]", false, "[]"),
    ];
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write(
        "subrosa.toml",
        &root.replace("\"util\", \"app\"", "\"tool\", \"gap\", \"go\", \"setgid\""),
    );
    for (name, program, args, listen, denied) in packages {
        let script = (RUNS.replace("PROGRAM", &format!("{program:?}")))
            .replace("ARGS", &format!("{args} as [&str; _]"))
            .replace("LISTEN", &listen.to_string())
            .replace("DENIED", &format!("{denied} as [&str; _]"));
        scratch.write(
            &format!("{name}/subrosa.toml"),
            &format!("[package]\nname = \"{name}\"\n"),
        );
        scratch.write(&format!("{name}/build.rs"), &script);
        scratch.write(&format!("{name}/src/lib.rs"), "pub fn f() {}\n");
    }
    for file in ["input.txt", "second.txt", "third.txt"] {
        scratch.write(file, "one");
    }
    // Runs a build, and checks its summary and why each run of a build script ran.
    let build = |compiled: &str, ran: &[&str]| {
        let output = scratch.sr(&["build"]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{stderr}");
        assert_eq!(summary(&output), format!("profile=dev · {compiled}\n"), "{stderr}");
        let mut why = scratch.why_scripts_ran();
        why.sort();
        assert_eq!(why, ran, "{stderr}");
    };
    let gap = "ran, because its last run was not tracked: `static` ended before its record";
    build("12 compiled, 0 reused", &["ran, because it has no earlier result"; 8]);
    let opaque = "ran, because its last run was not tracked: `setgid` wrote no record";
    build("2 compiled, 10 reused", &[opaque, gap]);
    // A script reads `input.txt`, its child reads `second.txt`, and the Go program opens `third.txt` through a call of its
    // own. Each reason names the path that the run read, not the real name, under which a record holds the metadata.
    for (dir, file) in [("tool", "input.txt"), ("tool", "second.txt"), ("go", "third.txt")] {
        scratch.write(file, "two");
        let changed = format!("ran, because the file `{dir}/../{file}` changed");
        build("3 compiled, 9 reused", &[opaque, gap, &changed]);
    }

    // subrosa in place of the program, as the tracer starts it.
    let calls = Scratch::new("calls").0.join("calls");
    for file in ["abs.txt", "append.txt", "dir/leaf", "skip/hidden.txt"] {
        fs::create_dir_all(calls.join(file).parent().unwrap()).unwrap();
        fs::write(calls.join(file), "one").unwrap();
    }
    std::os::unix::fs::symlink("nowhere", calls.join("link")).unwrap();
    std::os::unix::fs::symlink("loop", calls.join("loop")).unwrap();
    // `closed` can be listed but not searched, so a kept fixture can be removed.
    fs::create_dir(calls.join("closed")).unwrap();
    fs::set_permissions(calls.join("closed"), fs::Permissions::from_mode(0o600)).unwrap();
    for file in ["refused.txt", "unread.txt"] {
        fs::write(calls.join(file), "one").unwrap();
        fs::set_permissions(calls.join(file), fs::Permissions::from_mode(0o000)).unwrap();
    }
    assert_eq!(
        fs::read(calls.join("refused.txt")).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied,
        "the test runs as a user that is not root"
    );
    let dir = fs::canonicalize(&calls).unwrap();
    let output = Command::new(crate::support::executable())
        .arg("--sr-supervise")
        .arg(dir.join("record."))
        .arg("calls")
        .arg(format!("/nowhere/\n{}/skip/", dir.display()))
        .args(["", "", ""])
        .args([&program, Path::new("static"), Path::new("calls")])
        .current_dir(&dir)
        .env_clear()
        .env("WORD", "one")
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!((output.status.code(), stdout.as_str()), (Some(0), "WORD=one\n"));
    // The calls of the record `id` in `dir`: each path of `dir`, each socket, and the end. Each absolute path comes from
    // the start of the program.
    let events = |id: &str| {
        let record = record_events(&dir.join(format!("record.{id}")));
        let record = record.replace(&format!("{}/", dir.display()), "");
        (record.split('\0').skip(2))
            .filter(|event| !event.contains(" /") && !event.get(1..).is_some_and(|field| field.starts_with('/')))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let expected = [
        "Rabs.txt",
        "m10=ok abs.txt",
        "Kabs.txt",
        // As `W`, for a call that can make a link.
        "ylinked",
        "Wappend.txt",
        "Wmade",
        "Rhow-read.txt",
        "Whow-write.txt",
        "m10=2 link",
        "m11=ok link",
        "m10=40 loop",
        "Urefused.txt",
        "m10=13 closed/x",
        "Dclosed/x",
        "Uunread.txt",
        "Aabsent",
        "Sdir",
        "Rdir/leaf",
        "Rcrossing.txt",
        "Nsocket",
        "Nsock",
        "Ninet",
        "Z",
    ];
    assert_eq!(events("calls"), expected);
    // The program read no realtime clock. A run with no stream of entropy gets `AT_RANDOM` from the host.
    let calls = fs::read(dir.join("record.calls")).unwrap();
    let flags = subrosa::format::trace::parse(&calls).map(|record| (record.clock, record.entropy));
    assert_eq!(flags, Some((false, true)));
    // Leftover processes retain syscall service after subrosa exits. Includes program-group kills and arriving signals.
    // Then no process of subrosa holds the output of the program.
    let mut orphan = Command::new(crate::support::executable())
        .arg("--sr-supervise")
        .arg(dir.join("record."))
        .arg("orphan")
        .arg("")
        .args(["", "", ""])
        .args([&program, Path::new("static"), Path::new("orphan")])
        .current_dir(&dir)
        .env_clear()
        .process_group(0)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let (stdin, mut out) = (orphan.stdin.take(), String::new());
    std::io::Read::read_to_string(&mut orphan.stdout.take().unwrap(), &mut out).unwrap();
    assert_eq!((out.as_str(), orphan.wait().unwrap().code()), ("ready\n", Some(3)));
    // The end of an action kills its group.
    let group = format!("-{}", orphan.id());
    drop(Command::new("kill").args(["-s", "KILL", "--", &group]).status());
    // The server is the one process that holds the record open.
    let record = dir.join("record.orphan");
    let server = || {
        (fs::read_dir("/proc").unwrap().flatten()).find(|entry| {
            (fs::read_dir(entry.path().join("fd")).into_iter().flatten().flatten())
                .any(|fd| fs::read_link(fd.path()).is_ok_and(|link| link == record))
        })
    };
    let pid = server().unwrap().file_name();
    assert!(
        Command::new("kill")
            .args(["-s", "USR1"])
            .arg(&pid)
            .status()
            .unwrap()
            .success()
    );
    drop(stdin);
    while server().is_some() {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(events("orphan"), ["Rdir/leaf", "m10=ok dir/leaf", "Z"]);
    // subrosa reaps the server when the record ends, so the CPU time of the program counts for the parent of subrosa.
    let mut busy = Command::new(crate::support::executable())
        .arg("--sr-supervise")
        .arg(dir.join("record."))
        .arg("busy")
        .arg("")
        .args(["", "", ""])
        .args([&program, Path::new("static"), Path::new("busy")])
        .current_dir(&dir)
        .env_clear()
        .spawn()
        .unwrap();
    // After subrosa exits, its `stat` state is `Z`, and fields 13 and 14 after the name hold the CPU time of reaped
    // children in ticks of 10 ms. `busy` spends 30 ticks.
    let ended = loop {
        let stat = fs::read_to_string(format!("/proc/{}/stat", busy.id())).unwrap();
        let fields: Vec<String> = (stat.rsplit_once(')').unwrap().1.split_whitespace())
            .map(str::to_owned)
            .collect();
        if fields[0] == "Z" {
            break fields;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let ticks: u64 = (ended[13..15].iter()).map(|field| field.parse::<u64>().unwrap()).sum();
    assert!(ticks >= 25, "{ticks}");
    assert_eq!(busy.wait().unwrap().code(), Some(0));
    // A signal for subrosa reaches the program, and subrosa ends as the program ends, after the end of its record.
    let mut waiting = Command::new(crate::support::executable())
        .arg("--sr-supervise")
        .arg(dir.join("record."))
        .arg("wait")
        .arg("")
        .args(["", "", ""])
        .args([&program, Path::new("static"), Path::new("wait")])
        .current_dir(&dir)
        .env_clear()
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(waiting.stdout.take().unwrap()), &mut ready).unwrap();
    assert_eq!(ready, "ready\n");
    assert!(
        Command::new("kill")
            .arg(waiting.id().to_string())
            .status()
            .unwrap()
            .success()
    );
    // The program ends through the signal alone: its input stays open until subrosa ends.
    let stdin = waiting.stdin.take();
    let status = waiting.wait().unwrap();
    drop(stdin);
    let record = record_events(&dir.join("record.wait"));
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    assert_eq!((signal, record.ends_with('Z')), (Some(15), true), "{record:?}");
    // A program that may not be read (`PR_SET_DUMPABLE` 0) names its paths in memory that only `CAP_SYS_PTRACE` reads.
    // Without it, its record has no end, so its run keeps no result.
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let effective = (status.lines().find_map(|line| line.strip_prefix("CapEff:")))
        .and_then(|bits| u64::from_str_radix(bits.trim(), 16).ok())
        .unwrap();
    let ptrace = effective & 1 << 19 != 0;
    for call in ["open", "list"] {
        let id = format!("undumpable-{call}");
        let output = Command::new(crate::support::executable())
            .arg("--sr-supervise")
            .arg(dir.join("record."))
            .arg(&id)
            .arg("")
            .args(["", "", ""])
            .args([&program, Path::new("static"), Path::new("undumpable"), Path::new(call)])
            .current_dir(&dir)
            .env_clear()
            .output()
            .unwrap();
        let record = record_events(&dir.join(format!("record.{id}")));
        assert_eq!(
            (output.status.code(), record.ends_with('Z')),
            (Some(0), ptrace),
            "{record:?}"
        );
    }
}

/// A traced build helper must call the same shared library as its untraced run when the library has only DT_HASH.
/// The fixture provider returns `GLOB_NOSPACE`. The helper must exit 42 with and without tracing.
#[cfg(target_os = "linux")]
#[test]
fn a_build_helper_calls_its_system_v_hash_library() {
    let scratch = Scratch::new("sysv");
    scratch.write(
        "provider.c",
        "#include <glob.h>\nint glob(const char *p, int f, int (*e)(const char *,int), glob_t *g) { return GLOB_NOSPACE; }\n",
    );
    scratch.write(
        "probe.c",
        r#"#define _GNU_SOURCE
#include <dlfcn.h>
#include <glob.h>
int main(int argc, char **argv) {
    Dl_info owner, tracer;
    if (argc > 1 && (!dladdr(dlsym(RTLD_DEFAULT, "glob"), &owner) ||
                     !dladdr(dlsym(RTLD_DEFAULT, "sr_observe"), &tracer) ||
                     owner.dli_fbase != tracer.dli_fbase)) return 18;
    glob_t g = {0};
    return glob("absent-fixture-*", 0, 0, &g) == GLOB_NOSPACE ? 42 : 19;
}
"#,
    );
    for args in [
        &[
            "-shared",
            "-fPIC",
            "-Wl,--hash-style=sysv",
            "provider.c",
            "-o",
            "libprovider.so",
        ][..],
        &[
            "probe.c",
            "-L.",
            "-lprovider",
            "-ldl",
            "-Wl,-rpath,$ORIGIN",
            "-o",
            "probe",
        ],
    ] {
        let built = Command::new("cc").args(args).current_dir(&scratch.0).output().unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    }
    let probe = scratch.0.join("probe");
    assert_eq!(Command::new(&probe).status().unwrap().code(), Some(42));
    scratch.write(
        "util/build.rs",
        &format!(
            r#"fn main() {{
        let status = std::process::Command::new({probe:?}).arg("traced").status().unwrap();
        println!("cargo::rustc-env=PROVIDER={{}}", status.code().unwrap());
    }}"#
        ),
    );
    scratch.write(
        "util/src/lib.rs",
        "pub fn greet() -> &'static str { env!(\"PROVIDER\") }\n",
    );
    let run = scratch.sr(&["run", "-p", "app"]);
    assert_eq!(
        (run.status.code(), &run.stdout[..]),
        (Some(0), &b"42\n"[..]),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

/// A proc macro that calls the entry point of the C library that its input names. With `seen`, it lists `../listed`
/// through `glob`. It loads `../plugin/libplugin.so`, whose `word` gives its constant. It loads the C library, which
/// rustc has, by its name. It lists `../opened` through `fdopendir`. It reads an extended attribute of `../tagged`, whose
/// two last arguments Linux does not have, through `getxattr`. On Linux, it also lists `../listed64` through
/// `glob64`, and opens `../raw.txt` through `syscall` with `openat`, and on x86_64 `../raw-open.txt` with `open`. Each
/// other input walks `../tree`, globs below a directory of magic, or loads by its name a library that no process has.
/// On macOS, an input loads that library through `@rpath`. On Linux, an input examines `../tree` through `syscall`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const ENTRIES: &str = r#"extern crate proc_macro;

use std::{ffi::{CString, c_char, c_int, c_void}, ptr::null};

unsafe extern "C" {
    fn nftw(dir: *const c_char, each: *const c_void, open: c_int, flags: c_int) -> c_int;
    fn ftw(dir: *const c_char, each: *const c_void, open: c_int) -> c_int;
    fn fts_open(roots: *const *const c_char, options: c_int, compare: *const c_void) -> *mut c_void;
    fn fts_read(fts: *mut c_void) -> *const c_void;
    fn glob(pattern: *const c_char, flags: c_int, error: *const c_void, found: *mut [usize; 16]) -> c_int;
    fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *const c_void;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn fdopendir(fd: c_int) -> *mut c_void;
    fn readdir(dir: *mut c_void) -> *const c_void;
    fn getxattr(path: *const c_char, name: *const c_char, value: *mut u8, len: usize, at: u32, options: c_int) -> isize;
}

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn nftw64(dir: *const c_char, each: *const c_void, open: c_int, flags: c_int) -> c_int;
    fn ftw64(dir: *const c_char, each: *const c_void, open: c_int) -> c_int;
    fn fts64_open(roots: *const *const c_char, options: c_int, compare: *const c_void) -> *mut c_void;
    fn fts64_read(fts: *mut c_void) -> *const c_void;
    fn glob64(pattern: *const c_char, flags: c_int, error: *const c_void, found: *mut [usize; 16]) -> c_int;
    fn syscall(number: std::ffi::c_long, ...) -> std::ffi::c_long;
}

fn path(name: &str) -> CString {
    CString::new(format!("{}/../{name}", std::env::var("CARGO_MANIFEST_DIR").unwrap())).unwrap()
}

extern "C" fn each(_: *const c_char, _: *const c_void, _: c_int, _: *const c_void) -> c_int {
    0
}

extern "C" fn every(_: *const c_char, _: *const c_void, _: c_int) -> c_int {
    0
}

#[proc_macro]
pub fn call(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let (tree, mut found) = (path("tree"), [0; 16]);
    let (each, every, roots) = (each as *const c_void, every as *const c_void, [tree.as_ptr(), null()]);
    #[cfg(target_os = "linux")]
    let (number, libc) = (|x86_64, aarch64| if cfg!(target_arch = "x86_64") { x86_64 } else { aarch64 }, c"libc.so.6");
    #[cfg(target_os = "macos")]
    let libc = c"libSystem.B.dylib";
    unsafe {
        match input.to_string().as_str() {
            "seen" => {
                glob(path("listed/*.txt").as_ptr(), 0, null(), &mut found);
                let plugin = dlopen(path("plugin/libplugin.so").as_ptr(), 2);
                let word: extern "C" fn() -> u32 = std::mem::transmute(dlsym(plugin, c"word".as_ptr()));
                assert!(!dlopen(libc.as_ptr(), 2).is_null());
                let dir = fdopendir(open(path("opened").as_ptr(), 0));
                while !readdir(dir).is_null() {}
                assert_eq!(getxattr(path("tagged").as_ptr(), c"user.tag".as_ptr(), [0; 8].as_mut_ptr(), 8, 0, 0), 3);
                #[cfg(target_os = "linux")]
                {
                    glob64(path("listed64/*").as_ptr(), 0, null(), &mut found);
                    assert!(syscall(number(257, 56), -100, path("raw.txt").as_ptr(), 0) >= 0);
                    #[cfg(target_arch = "x86_64")]
                    assert!(syscall(2, path("raw-open.txt").as_ptr(), 0) >= 0);
                }
                return format!("pub const WORD: u32 = {};", word()).parse().unwrap();
            }
            "nftw" => assert_eq!(nftw(tree.as_ptr(), each, 8, 1), 0),
            "ftw" => assert_eq!(ftw(tree.as_ptr(), every, 8), 0),
            "fts" => {
                let fts = fts_open(roots.as_ptr(), 0x10, null());
                while !fts_read(fts).is_null() {}
            }
            "deep" => assert_eq!(glob(path("tree/*/*.txt").as_ptr(), 0, null(), &mut found), 0),
            "bare" => assert!(dlopen(c"libts-none.so".as_ptr(), 2).is_null()),
            #[cfg(target_os = "macos")]
            "rpath" => assert!(dlopen(c"@rpath/libts-none.so".as_ptr(), 2).is_null()),
            #[cfg(target_os = "linux")]
            "nftw64" => assert_eq!(nftw64(tree.as_ptr(), each, 8, 1), 0),
            #[cfg(target_os = "linux")]
            "ftw64" => assert_eq!(ftw64(tree.as_ptr(), every, 8), 0),
            #[cfg(target_os = "linux")]
            "fts64" => {
                let fts = fts64_open(roots.as_ptr(), 0x10, null());
                while !fts64_read(fts).is_null() {}
            }
            #[cfg(target_os = "linux")]
            "raw" => assert_eq!(syscall(number(262, 79), -100, tree.as_ptr(), [0u64; 32].as_mut_ptr(), 0), 0),
            _ => panic!(),
        }
    }
    proc_macro::TokenStream::new()
}
"#;

/// Contract: C-library calls enumerate directories for `glob`, `nftw`, `ftw`, `fts_open`, and `fdopendir`. The
/// loader maps each library of `dlopen` the same way. On Linux a program also calls the kernel through `syscall`, as
/// jemalloc in rustc does. A compile whose proc macro reads through one of them keeps a result only when its trace
/// holds what the macro read. A glob with magic only in its last name keys its directory. `fdopendir` keys the
/// directory of its descriptor. `dlopen` keys the library of its path. `getxattr` keys the value of its attribute. An
/// open through `syscall` keys its file. A change of each compiles the crate again. A load by name of a library that the
/// process has searches no directory, so its compile stays tracked. On Linux a `newfstatat` through `syscall` is a
/// metadata reply of the macro, so its compile keys the identity, the mode, and the owner of the directory that it
/// examined. Other such calls, such as tree walks, globs with magic in a directory, and loads by name of an absent
/// library, leave records that miss an event, so their compile keeps no result. Catches each such entry point that the
/// tracer does not see, a shim of `dlopen` that loads no library, and a load by name that makes each compile impure.
/// Oracle: the fixture, by hand, and the documented behavior of glibc and of libSystem. `glob` lists the directory
/// before the last name of its pattern. `fdopendir` reads the entries of its descriptor. `fts_open` (`FTS_PHYSICAL`,
/// 0x10) and `nftw` (`FTW_PHYS`, 1) visit each entry of the tree. `dlopen` maps a library that a name finds only
/// through the search of the loader. The numbers of `openat`, `open`, and `newfstatat` are those of the kernel for each
/// architecture.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_read_that_the_c_library_makes_itself_is_an_input_or_a_gap() {
    let scratch = Scratch::new("entries");
    let mut gaps = vec!["nftw", "ftw", "fts", "deep", "bare"];
    // The crates that a build keys besides `seen`: `raw` on Linux.
    let mut tracked = Vec::new();
    match cfg!(target_os = "linux") {
        true => {
            gaps.extend(["nftw64", "ftw64", "fts64"]);
            tracked.push("raw");
        }
        false => gaps.push("rpath"),
    }
    let members: Vec<String> = (["walks", "seen"].iter().chain(&gaps).chain(&tracked))
        .map(|name| format!("\"{name}\""))
        .collect();
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &root.replace("\"util\", \"app\"", &members.join(", ")));
    scratch.write(
        "walks/subrosa.toml",
        "[package]\nname = \"walks\"\n\n[crates.walks]\nkind = \"proc-macro\"\n",
    );
    scratch.write("walks/src/lib.rs", ENTRIES);
    for name in gaps.iter().chain(&tracked).chain(&["seen"]) {
        scratch.write(
            &format!("{name}/subrosa.toml"),
            &format!("[package]\nname = \"{name}\"\n\n[deps]\nwalks = true\n"),
        );
        scratch.write(&format!("{name}/src/lib.rs"), &format!("walks::call!({name});\n"));
    }
    for file in [
        "tree/a.txt",
        "tree/sub/b.txt",
        "listed/a.txt",
        "listed64/a",
        "opened/a",
        "tagged",
        "raw.txt",
        "raw-open.txt",
    ] {
        scratch.write(file, "one");
    }
    let tagged = scratch.0.join("tagged");
    tag(&tagged, c"user.tag", "one");
    let plugin = |word: u32| {
        scratch.write(
            "plugin/lib.rs",
            &format!("#[unsafe(no_mangle)]\npub extern \"C\" fn word() -> u32 {{\n    {word}\n}}\n"),
        );
        let built = Command::new("rustc")
            .args(["--edition", "2024", "--crate-type", "cdylib", "-o"])
            .args([scratch.0.join("plugin/libplugin.so"), scratch.0.join("plugin/lib.rs")])
            .output()
            .unwrap();
        assert!(built.status.success(), "{built:?}");
    };
    plugin(1);
    // Runs a build, and checks its summary and why `seen`, each crate of `gaps`, and each crate of `tracked` compiled.
    let impure = "ran, because its last run was not tracked: the record of `rustc` misses an event";
    let build = |(compiled, reused): (usize, usize), (seen, gap, kept): (&str, &str, &str)| {
        let output = scratch.sr(&["build"]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{stderr}");
        let counts = format!("profile=dev · {compiled} compiled, {reused} reused\n");
        assert_eq!(summary(&output), counts, "{stderr}");
        let why = |name: &str| {
            let why = String::from_utf8(scratch.sr(&["why", "rebuild", name]).stdout).unwrap();
            why.split_once(": ")
                .map(|(_, why)| why.trim_end().to_owned())
                .unwrap_or(why)
        };
        assert_eq!(why("seen"), seen);
        for name in &gaps {
            assert_eq!(why(name), gap, "{name}");
        }
        for name in &tracked {
            assert_eq!(why(name), kept, "{name}");
        }
    };
    let (new, taken) = ("ran, because it has no earlier result", "took its earlier result");
    build((gaps.len() + tracked.len() + 2, 0), (new, new, new));
    build((gaps.len(), tracked.len() + 2), (taken, impure, taken));
    // The record of `fdopendir` names the real path of its descriptor. The last three inputs are those of Linux, and
    // the last of x86_64.
    let edits: [(&str, &dyn Fn()); 7] = [
        ("seen/../listed/", &|| scratch.write("listed/b.txt", "")),
        ("seen/../plugin/libplugin.so", &|| plugin(2)),
        ("opened/", &|| scratch.write("opened/b", "")),
        ("seen/../tagged/user.tag", &|| tag(&tagged, c"user.tag", "two")),
        ("seen/../listed64/", &|| scratch.write("listed64/b", "")),
        ("seen/../raw.txt", &|| scratch.write("raw.txt", "two")),
        ("seen/../raw-open.txt", &|| scratch.write("raw-open.txt", "two")),
    ];
    let shown = match (cfg!(target_os = "linux"), cfg!(target_arch = "x86_64")) {
        (true, true) => 7,
        (true, false) => 6,
        (false, _) => 4,
    };
    for (input, edit) in &edits[..shown] {
        edit();
        let changed = format!("ran, because the file `{input}` changed");
        build((gaps.len() + 1, tracked.len() + 1), (&changed, impure, taken));
    }
    // The mode of the directory that `raw` examined is a field of its metadata.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(scratch.0.join("tree"), fs::Permissions::from_mode(0o700)).unwrap();
        build(
            (gaps.len() + 1, 2),
            (taken, impure, "ran, because the file `raw/../tree` changed"),
        );
    }
}

/// Windows reports file attributes and allocated size through the native API. A macro can use either reply.
/// Each query that the validator cannot replay must explain why its crate compiled again.
/// The fixture selects each native query by name. The explanation must name its reply instead of hiding the
/// rerun reason.
#[cfg(windows)]
#[test]
fn a_macro_that_uses_unverified_windows_file_metadata_keeps_its_reason() {
    let scratch = Scratch::new("native-metadata");
    let members = ["attributes", "allocated", "wide"];
    scratch.root(&["query", "attributes", "allocated", "wide"], "");
    scratch.write(
        "query/subrosa.toml",
        "[package]\nname = \"query\"\n\n[crates.query]\nkind = \"proc-macro\"\n",
    );
    scratch.write(
        "query/src/lib.rs",
        include_str!("../fixtures/tracer/windows_metadata.rs"),
    );
    for name in members {
        scratch.write(
            &format!("{name}/subrosa.toml"),
            &format!("[package]\nname = \"{name}\"\n\n[deps]\nquery = true\n"),
        );
        scratch.write(&format!("{name}/src/lib.rs"), &format!("query::file!({name});\n"));
    }
    for _ in 0..2 {
        let output = scratch.sr(&["build"]);
        assert_eq!(output.status.code(), Some(0));
    }
    let attributes = "native file metadata that its trace cannot validate";
    // Both size calls request FILE_COMPRESSION_INFORMATION, a 16-byte record of class 28, for the manifest.
    let allocated = "metadata that subrosa cannot validate from NtQueryInformationFile for `subrosa.toml` (class 28, status 0x00000000, capacity 16, flags 0x0)";
    for (name, reply) in members.into_iter().zip([attributes, allocated, allocated]) {
        let why = scratch.sr(&["why", "rebuild", name]);
        let why = String::from_utf8(why.stdout).unwrap();
        assert_eq!(
            why.trim_end().split_once(": ").unwrap().1,
            format!("ran, because its last run was not tracked: `rustc.exe` received {reply}"),
            "{name}: {why}"
        );
    }
}

/// A generator can use the file length from a Windows metadata reply with a truncated name.
/// The same reply reuses the generator. A new length must reach the executable. The generator also takes the reply for a
/// directory outside the project. Another program can write there at each moment, as in the temporary directory of the
/// user. So a new entry, which moves the times of the directory, starts nothing again. Catches a build script with a shell
/// of MSYS that runs in each build, or that stops the build with SR5032.
#[cfg(windows)]
#[test]
fn a_generator_reuses_the_fixed_windows_file_information_reply() {
    let scratch = Scratch::new("file-all");
    scratch.root(&["app"], "");
    scratch.write("app/subrosa.toml", "[package]\nname = \"app\"\n");
    scratch.write("app/build.rs", include_str!("../fixtures/tracer/windows_file_all.rs"));
    scratch.write(
        "app/src/main.rs",
        "fn main() { println!(\"{}\", env!(\"INPUT_BYTES\")); }\n",
    );
    let program = scratch.0.join("target/debug/app.exe");
    for (bytes, count, printed) in [
        ("abc", "3 compiled, 0 reused", "3\n"),
        ("0123456789", "2 compiled, 1 reused", "10\n"),
    ] {
        scratch.write("app/metadata-input.txt", bytes);
        assert_eq!(summary(&scratch.sr(&["build"])), format!("profile=dev · {count}\n"));
        assert_eq!(
            String::from_utf8(Command::new(&program).output().unwrap().stdout).unwrap(),
            printed
        );
        fs::write(scratch.0.with_file_name(bytes), "").unwrap();
        assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 0 compiled, 3 reused\n");
    }
}

/// A build script reads a file and a directory of the selected dependency.
/// An inactive alias must not replace them. A cached build must detect a missing file and a new directory entry.
#[test]
fn a_build_script_reads_only_the_selected_dependency_files() {
    let scratch = Scratch::new("dependency-files");
    scratch.root(&["app", "util", "other"], "");
    scratch.write("other/subrosa.toml", "[package]\nname = \"other\"\n");
    scratch.write("other/src/lib.rs", "");
    let manifest = r#"[package]
name = "app"

[deps]
ui = { package = "util", files = { THEME = "theme", ICONS = "icons" } }
alternate = { package = "other", when = 'cfg(target_os = "none")', files = { THEME = "missing" } }
"#;
    scratch.write("app/subrosa.toml", manifest);
    scratch.write("util/theme", "blue");
    scratch.write("util/icons/a", "");
    scratch.write(
        "app/build.rs",
        r#"use std::{env, fs};
fn main() {
    let color = fs::read_to_string(env::var_os("RUST_DEP_FILE_THEME").unwrap()).unwrap();
    let icons = fs::read_dir(env::var_os("RUST_DEP_FILE_ICONS").unwrap()).unwrap().count();
    println!("cargo::rustc-env=RESULT={color} {icons}");
}
"#,
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    assert!(option_env!(\"RUST_DEP_FILE_THEME\").is_none());\n    print!(\"{}\", env!(\"RESULT\"));\n}\n",
    );
    let run = || scratch.sr(&["run", "-p", "app"]);
    let check = |value: &str| {
        let got = run();
        assert_eq!((got.status.code(), got.stdout.as_slice()), (Some(0), value.as_bytes()));
    };
    check("blue 1");
    scratch.write("util/icons/.new", "");
    check("blue 2");
    scratch.write("util/theme", "green");
    check("green 2");
    fs::remove_file(scratch.0.join("util/theme")).unwrap();
    let missing = run();
    let error = String::from_utf8(missing.stderr).unwrap();
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        error.contains("SR5009") && error.contains("THEME") && error.contains("theme"),
        "{error}"
    );
    scratch.write("util/theme", "blue");
    fs::remove_file(scratch.0.join("util/icons/.new")).unwrap();
    check("blue 1");
    let script = scratch.0.join("app/build.rs");
    let original = fs::read(&script).unwrap();
    let export = scratch.sr(&["export"]);
    let warnings = String::from_utf8(export.stderr).unwrap();
    assert_eq!(export.status.code(), Some(0), "{warnings}");
    for key in ["RUST_DEP_FILE_THEME", "RUST_DEP_FILE_ICONS"] {
        assert!(warnings.contains("SR3012") && warnings.contains(key), "{warnings}");
    }
    assert_eq!(fs::read(script).unwrap(), original);
    scratch.write(
        "app/subrosa.toml",
        &manifest.replace("target_os = \"none\"", "not(target_os = \"none\")"),
    );
    let conflict = run();
    let error = String::from_utf8(conflict.stderr).unwrap();
    assert_eq!(conflict.status.code(), Some(1));
    assert!(error.contains("SR4003") && error.contains("THEME"), "{error}");
}
