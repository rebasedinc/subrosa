//! The basic contracts of a build: what it reads, the keys and the trees of its actions, and its records.

use super::Scratch;
use super::UNTRACKED;
use super::flushed;
use super::manifest;
use super::pinned;
use super::records;
use super::summary;
use super::support::unwaited;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;

/// The first build prepares the workspace output directory before a script inspects it from a member.
/// Creating it during publication gives the script a different input on its first run.
/// The fixture runs each command from `app`. Only the workspace root should contain `target`.
#[test]
fn a_build_script_sees_the_output_directory_on_its_first_command() {
    for operation in ["build", "run", "test"] {
        let scratch = Scratch::new(operation);
        scratch.write(
            "app/build.rs",
            r#"fn main() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    assert!(root.join("target").is_dir(), "the workspace output directory is missing");
}
"#,
        );
        let output = scratch
            .command(&[operation, "-p", "app"])
            .current_dir(scratch.0.join("app"))
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{operation}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(scratch.0.join("target").is_dir());
        assert!(!scratch.0.join("app/target").exists());
    }
}

/// A build script can read a file's length without opening it. Reusing only its file kind gives the previous program.
/// The input literals have two and five bytes. The program must print those lengths in order.
#[test]
fn a_file_length_read_by_a_build_script_reaches_the_program() {
    let scratch = Scratch::new("build-metadata");
    scratch.write(
        "app/build.rs",
        "fn main() { let n = std::fs::metadata(\"input\").unwrap().len(); println!(\"cargo:rustc-env=LENGTH={n}\"); }\n",
    );
    scratch.write("app/src/main.rs", "fn main() { println!(\"{}\", env!(\"LENGTH\")); }\n");
    for (bytes, expected) in [("ab", "2\n"), ("12345", "5\n")] {
        scratch.write("app/input", bytes);
        let run = scratch.sr(&["run", "-p", "app"]);
        assert_eq!(
            (run.status.code(), run.stdout.as_slice()),
            (Some(0), expected.as_bytes()),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
    }
}

/// A script that sees two lengths of one workspace input cannot publish a program containing both.
/// Comparing only its last reply with the file after execution accepts that mixed program.
/// The fixture replaces two bytes with five between reads. A later build must print `5 5`.
#[test]
fn changing_a_metadata_input_during_the_script_refuses_publication() {
    let scratch = Scratch::new("metadata-during");
    scratch.write("app/input", "ab");
    refuses_mixed_metadata(
        &scratch,
        "app/input",
        r#"std::fs::metadata("input").unwrap().len()"#,
        "",
        || {
            scratch.write("app/input", "abcde");
        },
    );
    let repaired = scratch.sr(&["run", "-p", "app"]);
    assert_eq!(
        (repaired.status.code(), repaired.stdout.as_slice()),
        (Some(0), b"5 5\n".as_slice())
    );
}

/// An entry from the build or the script cannot hide a concurrent writer's change to the workspace timestamp.
/// The fixture advances the filesystem timestamp by 24 hours during the first run. The mixed reads must produce
/// SR5032.
#[test]
fn changing_the_workspace_timestamp_during_a_script_refuses_publication() {
    let read = r#"std::fs::metadata(std::env::current_dir().unwrap().parent().unwrap()).unwrap()
        .modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()"#;
    for write in [
        "",
        r#"std::fs::write(std::env::current_dir().unwrap().parent().unwrap().join("generated"), []).unwrap();"#,
    ] {
        let scratch = Scratch::new("root-metadata-during");
        refuses_mixed_metadata(&scratch, ".", read, write, || {
            let mut options = fs::File::options();
            options.read(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt as _;
                use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES};
                options
                    .access_mode(FILE_WRITE_ATTRIBUTES)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
            }
            let before = scratch.0.metadata().unwrap().modified().unwrap();
            options
                .open(&scratch.0)
                .unwrap()
                .set_modified(before + std::time::Duration::from_hours(24))
                .unwrap();
        });
    }
}

/// A script can observe the directory timestamp change from its own file creation. A blanket refusal prevents its consumer from building.
/// The build script supplies `generated`. The program must print both the observed change and the generated
/// value.
#[test]
fn a_script_can_publish_its_own_directory_change() {
    let scratch = Scratch::new("own-directory-change");
    fs::create_dir(scratch.0.join("app/inputs")).unwrap();
    scratch.write(
        "app/build.rs",
        r#"fn main() {
    let inputs = std::path::Path::new("inputs");
    let modified = || inputs.metadata().unwrap().modified().unwrap();
    let before = modified();
    std::fs::write(inputs.join("generated"), "generated").unwrap();
    println!("cargo:rustc-env=CHANGED={}", modified() != before);
}
"#,
    );
    scratch.write(
        "app/src/main.rs",
        r#"fn main() { println!("{} {}", env!("CHANGED"), include_str!("../inputs/generated")); }"#,
    );
    super::age(&scratch.0.join("app"));
    let run = scratch.sr(&["run", "-p", "app"]);
    assert_eq!(
        (run.status.code(), run.stdout.as_slice()),
        (Some(0), b"true generated\n".as_slice()),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(fs::read(scratch.0.join("app/inputs/generated")).unwrap(), b"generated");
}

/// Contract: the times of a directory outside the checkout are no input of a run. Another process, or git, can change
/// such a directory at each moment, so a build script that examines it before and after a change keeps its result.
/// Catches a run that takes the two states for a second writer of the project: the build then fails with SR5032, or
/// the script runs again in each build. Oracle: the fixture, by hand. The script changes the directory through a link
/// below the store, which the tracer does not record, and proves that it got two times. The first build passes, and
/// the second build starts nothing.
#[cfg(unix)]
#[test]
fn a_directory_outside_the_checkout_can_change_while_a_script_examines_it() {
    let scratch = Scratch::new("outside-directory-change");
    let outside = scratch.0.parent().unwrap().join("outside");
    fs::create_dir(&outside).unwrap();
    scratch.write(
        "app/build.rs",
        &r#"fn main() {
    let outside = std::path::Path::new(OUTSIDE);
    let modified = || outside.metadata().unwrap().modified().unwrap();
    let before = modified();
    let alias = std::path::Path::new(STORE).join("alias");
    std::os::unix::fs::symlink(outside, &alias).unwrap();
    std::fs::write(alias.join("other"), "").unwrap();
    std::fs::remove_file(alias.join("other")).unwrap();
    std::fs::remove_file(&alias).unwrap();
    assert!(modified() > before);
}
"#
        .replace("OUTSIDE", &format!("{outside:?}"))
        .replace("STORE", &format!("{:?}", scratch.0.join("store"))),
    );
    super::age(&outside);
    let first = scratch.sr(&["build"]);
    assert_eq!(first.status.code(), Some(0));
    assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 0 compiled, 4 reused\n");
}

/// Contract: an entry that comes while a script looks for it is a change of that run, and no conflict. The run keeps
/// no result, so the build reports SR5012 and goes on. Catches a run whose two answers, no entry and then an entry,
/// stop the build with SR5032 as two revisions of one input do. Oracle: the fixture, by hand. The script of `app`
/// finds no `marks/two`, makes `marks/one`, and waits for `marks/two`, which the script of `util` makes.
/// The two build scripts need two CPU slots at one time. Its own machine keeps both slots available.
#[test]
fn own_machine_a_file_of_another_script_that_comes_while_a_script_waits_stops_no_build() {
    let scratch = Scratch::new("awaited-entry");
    let marks = scratch.0.join("marks");
    fs::create_dir(&marks).unwrap();
    let wait = r#"fn main() {
    let marks = std::path::Path::new(MARKS);
    BEFORE
    let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !marks.join(OTHER).exists() {
        assert!(std::time::Instant::now() < end, "the other build script does not run at once");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    AFTER
}
"#
    .replace("MARKS", &format!("{marks:?}"));
    let make = |name: &str| format!("std::fs::write(marks.join({name:?}), []).unwrap();");
    let first = format!("assert!(!marks.join(\"two\").exists());\n    {}", make("one"));
    for (package, other, before, after) in [
        ("app", "two", first, String::new()),
        ("util", "one", String::new(), make("two")),
    ] {
        let script = (wait.replace("OTHER", &format!("{other:?}")))
            .replace("BEFORE", &before)
            .replace("AFTER", &after);
        scratch.write(&format!("{package}/build.rs"), &script);
    }
    let built = scratch.sr(&["build"]);
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert_eq!(built.status.code(), Some(0), "{stderr}");
    assert!(
        stderr.contains("warning[SR5012]: `marks/two` changed while the build script of `app` ran"),
        "{stderr}"
    );
    assert!(!stderr.contains("SR5032"), "{stderr}");
}

/// Contract: build scripts can fill one directory of the workspace at one time. The entries of the other script are no
/// second revision of an input. Catches a build that stops with SR5032 for the times of that directory, and a script
/// that runs again in the next build. Oracle: the fixture, by hand. Each script finds `made`, and fills it after the
/// other one found it too. So the second one meets two states. Each writes `both`, so that file is no input. On Unix
/// the scripts name it through a link, and the reply of the open file names its real path. The first build passes, and
/// the second build starts nothing.
/// The two build scripts need two CPU slots at one time. Its own machine keeps both slots available.
#[test]
fn own_machine_build_scripts_fill_one_directory_at_one_time() {
    let scratch = Scratch::new("shared-directory");
    let beside = scratch.0.parent().unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(beside, beside.join("link")).unwrap();
    let both = beside.join(if cfg!(unix) { "link/both" } else { "both" });
    fs::create_dir(scratch.0.join("made")).unwrap();
    for package in ["app", "util"] {
        let script = r#"use std::io::Write as _;

fn main() {
    std::fs::create_dir_all("../made").unwrap();
    let mut both = std::fs::File::options().create(true).append(true).open(BOTH).unwrap();
    both.write_all(b"1").unwrap();
    for _ in 0..6000 {
        if both.metadata().unwrap().len() == 2 {
            return std::fs::create_dir("../made/PACKAGE").unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the other build script does not run at once");
}
"#;
        let script = script.replace("BOTH", &format!("{both:?}")).replace("PACKAGE", package);
        scratch.write(&format!("{package}/build.rs"), &script);
    }
    let first = scratch.sr(&["build"]);
    assert_eq!(
        first.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 0 compiled, 6 reused\n");
}

/// Contract: a file that a run makes and removes is no input of the run, also with a directory behind a link. The reply of
/// the open file names its real path. The shell of macOS makes such a file in `/var/tmp` for each here-document, and
/// `/var` is a link. Catches SR5012, and a script that runs again in each build. Oracle: the fixture, by hand.
#[cfg(unix)]
#[test]
fn a_script_keeps_its_result_when_it_removes_its_own_file_behind_a_link() {
    let scratch = Scratch::new("removed-file");
    let beside = scratch.0.parent().unwrap();
    std::os::unix::fs::symlink(beside, beside.join("link")).unwrap();
    scratch.write(
        "app/build.rs",
        &r#"fn main() {
    let file = std::fs::File::create_new(GONE).unwrap();
    assert_eq!(file.metadata().unwrap().len(), 0);
    std::fs::remove_file(GONE).unwrap();
}
"#
        .replace("GONE", &format!("{:?}", beside.join("link/gone"))),
    );
    let first = scratch.sr(&["build"]);
    assert_eq!(first.status.code(), Some(0));
    assert!(!String::from_utf8_lossy(&first.stderr).contains("SR5012"));
    assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 0 compiled, 4 reused\n");
}

/// A generator can write inside a directory while an editor replaces that directory. The build must reject both revisions together.
/// The fixture renames the original directory between reads. The new native identity must cause SR5032.
#[test]
fn a_generated_file_cannot_hide_replacement_of_its_directory() {
    let scratch = Scratch::new("replaced-input-directory");
    let package = scratch.0.join("app");
    for dir in ["inputs", "replacement"] {
        fs::create_dir(package.join(dir)).unwrap();
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{FileTimesExt as _, OpenOptionsExt as _};
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES};
        let first = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        fs::File::options()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(package.join("inputs"))
            .unwrap()
            .set_times(fs::FileTimes::new().set_created(first))
            .unwrap();
    }
    let read = if cfg!(windows) {
        r#"std::os::windows::fs::MetadataExt::creation_time(&std::fs::metadata("inputs").unwrap())"#
    } else {
        r#"std::os::unix::fs::MetadataExt::ino(&std::fs::metadata("inputs").unwrap())"#
    };
    refuses_mixed_metadata(
        &scratch,
        "app/inputs",
        read,
        r#"std::fs::write("inputs/generated", []).unwrap();"#,
        || {
            fs::rename(package.join("inputs"), package.join("previous")).unwrap();
            fs::rename(package.join("replacement"), package.join("inputs")).unwrap();
        },
    );
}

/// Creating a file cannot change its directory's permissions. An external permission change must stop publication.
/// The fixture changes mode 0755 to 0700 between reads. The generated file cannot explain the mode change.
#[cfg(unix)]
#[test]
fn a_generated_file_cannot_hide_a_directory_permission_change() {
    use std::os::unix::fs::PermissionsExt as _;

    let scratch = Scratch::new("directory-permissions-during");
    let dir = scratch.0.join("app/inputs");
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    refuses_mixed_metadata(
        &scratch,
        "app/inputs",
        r#"std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata("inputs").unwrap().permissions()) & 0o777"#,
        r#"std::fs::write("inputs/generated", []).unwrap();"#,
        || fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap(),
    );
}

/// Runs the script through two metadata reads with the writer between them.
fn refuses_mixed_metadata(scratch: &Scratch, name: &str, read: &str, write: &str, change: impl FnOnce()) {
    scratch.write(
        "app/build.rs",
        &r#"fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let value = || READ;
    let first = value();
    if !std::path::Path::new("../target/first").exists() {
        WRITE
        std::fs::write("../target/first", []).unwrap();
        let started = std::time::Instant::now();
        while !std::path::Path::new(RESUME).exists() {
            assert!(started.elapsed().as_secs() < 30);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    println!("cargo:rustc-env=LENGTHS={first} {}", value());
}
"#
        .replace("READ", read)
        .replace("WRITE", write)
        .replace("RESUME", &format!("{:?}", scratch.0.join("store/gate/continue"))),
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() { println!(\"{}\", env!(\"LENGTHS\")); }\n",
    );
    let log = scratch.0.join("stderr");
    let mut child = scratch
        .command(&["run", "-p", "app"])
        .stdout(Stdio::piped())
        .stderr(fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    super::test::await_file(&scratch.0.join("target/first"), &mut child, &log);
    change();
    scratch.write("store/gate/continue", "");
    let run = child.wait_with_output().unwrap();
    let stderr = fs::read_to_string(log).unwrap();
    assert_eq!((run.status.code(), run.stdout), (Some(1), Vec::new()), "{stderr}");
    assert!(stderr.contains(&format!("error[SR5032]: `{name}` changed")), "{stderr}");
    assert!(
        !scratch
            .0
            .join("target/debug")
            .join(format!("app{}", std::env::consts::EXE_SUFFIX))
            .exists()
    );
}

/// A declared content input also keys its native modification time. A timestamp-only edit changes the program.
/// The test sets two exact timestamps on one file. Reusing the first value would print the wrong epoch seconds.
#[test]
fn a_declared_content_input_keeps_its_observed_modification_time() {
    use std::time::{Duration, UNIX_EPOCH};

    let scratch = Scratch::new("build-mtime");
    scratch.write("app/input", "unchanged");
    scratch.write(
        "app/build.rs",
        r#"fn main() {
    println!("cargo:rerun-if-changed=input");
    let time = std::fs::metadata("input").unwrap().modified().unwrap();
    println!("cargo:rustc-env=STAMP={}", time.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs());
}
"#,
    );
    scratch.write("app/src/main.rs", "fn main() { println!(\"{}\", env!(\"STAMP\")); }\n");
    for seconds in [1_600_000_000, 1_700_000_000] {
        fs::File::options()
            .write(true)
            .open(scratch.0.join("app/input"))
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
        let run = scratch.sr(&["run", "-p", "app"]);
        assert_eq!(
            (run.status.code(), run.stdout),
            (Some(0), format!("{seconds}\n").into_bytes())
        );
    }
}

/// A lookup through a link and a lookup of the link can return different sizes for one name.
/// The targets each contain two bytes. Their link names have lengths one and four. Confusing either read
/// changes the printed pair.
#[cfg(unix)]
#[test]
fn retargeting_a_link_preserves_both_native_observations() {
    let scratch = Scratch::new("build-link-stat");
    scratch.write(
        "app/build.rs",
        r#"fn main() {
    let target = std::fs::metadata("input").unwrap();
    let link = std::fs::symlink_metadata("input").unwrap();
    println!("cargo:rustc-env=SIZES={} {}", target.len(), link.len());
}
"#,
    );
    scratch.write("app/src/main.rs", "fn main() { println!(\"{}\", env!(\"SIZES\")); }\n");
    let link = scratch.0.join("app/input");
    for (target, expected) in [("a", "2 1\n"), ("long", "2 4\n")] {
        scratch.write(&format!("app/{target}"), "ab");
        std::os::unix::fs::symlink(target, &link).unwrap();
        let run = scratch.sr(&["run", "-p", "app"]);
        assert_eq!((run.status.code(), run.stdout), (Some(0), expected.as_bytes().to_vec()));
        fs::remove_file(&link).unwrap();
    }
}

/// Contract: a build remembers each result that it took from the store or that a tracked run gave, with the reads that
/// keyed it (`exec::Recall`). A later build takes each such result with no lookup in the store while those reads hold,
/// also when an action that is not tracked runs again. A consumer of the outputs of a run that is not tracked keeps
/// its result while those outputs stay equal. Catches a build that reads the store for each action when one action
/// runs, and a recall that keeps a result after its source or its generated input changed. Oracle: the fixture, by
/// hand. The run of the build script of `made` is not tracked ([`UNTRACKED`]). A cold build looks up each of the five
/// actions, and each later build looks up the run and each action whose input changed. A change of `value.txt`
/// changes `$OUT_DIR/value.rs`, which `made` reads, so `made` and `app` compile again.
#[test]
fn a_build_reads_the_store_only_for_an_action_whose_inputs_changed() {
    let scratch = Scratch::new("recall");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write(
        "subrosa.toml",
        &root.replace("\"util\", \"app\"", "\"util\", \"made\", \"app\""),
    );
    scratch.write("made/subrosa.toml", "[package]\nname = \"made\"\n");
    scratch.write("made/build.rs", UNTRACKED);
    scratch.write("made/value.txt", "one");
    scratch.write(
        "made/src/lib.rs",
        "include!(concat!(env!(\"OUT_DIR\"), \"/value.rs\"));\n",
    );
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nutil = true\nmade = true\n",
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{} {}\", util::greet(), made::VALUE);\n}\n",
    );
    let app = scratch
        .0
        .join("target/debug")
        .join(format!("app{}", std::env::consts::EXE_SUFFIX));
    let build = || {
        let trace = scratch.0.with_extension("trace.json");
        let output = scratch.sr(&["--trace", trace.to_str().unwrap(), "build"]);
        assert_eq!(output.status.code(), Some(0));
        let text = fs::read_to_string(&trace).unwrap();
        let mut looked: Vec<String> = (text.lines())
            .filter(|line| line.contains(r#""cat":"lookup""#))
            .map(|line| {
                let field = |key: &str| {
                    line.split_once(&format!("\"{key}\":\""))
                        .unwrap()
                        .1
                        .split('"')
                        .next()
                        .unwrap()
                };
                let run = if line.contains(r#""run":true"#) { " run" } else { "" };
                format!("{} {}{run}", field("name"), field("crate"))
            })
            .collect();
        looked.sort();
        looked.dedup();
        let printed = Command::new(&app).output().unwrap().stdout;
        (summary(&output), looked, String::from_utf8(printed).unwrap())
    };
    let each = [
        "app app",
        "made build-script-build",
        "made build-script-build run",
        "made made",
        "util util",
    ];
    let finished = |compiled: usize| format!("profile=dev · {compiled} compiled, {} reused\n", 5 - compiled);
    let expected = |compiled: usize, looked: &[&str], printed: &str| {
        let looked = looked.iter().map(|&action| action.to_owned()).collect();
        (finished(compiled), looked, printed.to_owned())
    };
    let run = "made build-script-build run";
    assert_eq!(build(), expected(5, &each, "hi one\n"));
    assert_eq!(build(), expected(1, &[run], "hi one\n"));
    scratch.write("util/src/lib.rs", "pub fn greet() -> &'static str {\n    \"ho\"\n}\n");
    assert_eq!(build(), expected(3, &["app app", run, "util util"], "ho one\n"));
    scratch.write("made/value.txt", "two");
    assert_eq!(build(), expected(3, &["app app", run, "made made"], "ho two\n"));
    assert_eq!(build(), expected(1, &[run], "ho two\n"));
}

/// Contract: commands that start at once on one store run each probe of the toolchain once, as they run each compile
/// once. A command that finds no note of a probe claims the probe, and each other command reads its note
/// (`engine::inputs::probe`). Catches cold commands that each run the same probes. Oracle: four builds at once on a
/// fresh store start the processes that one build alone starts on another fresh store, by name.
#[test]
fn builds_that_start_at_once_run_each_probe_once() {
    let processes = |name: &str, clients: usize| {
        let scratch = Scratch::new(name);
        let traces: Vec<PathBuf> = (0..clients)
            .map(|client| scratch.0.with_extension(format!("{client}.json")))
            .collect();
        let builds: Vec<_> = (traces.iter())
            .map(|trace| {
                let mut build = scratch.command(&["--trace", trace.to_str().unwrap(), "build"]);
                build.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
            })
            .collect();
        for build in builds {
            let output = build.wait_with_output().unwrap();
            assert_eq!(
                output.status.code(),
                Some(0),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let mut names: Vec<String> = (traces.iter())
            .flat_map(|trace| {
                let text = fs::read_to_string(trace).unwrap();
                let starts: Vec<String> = (text.lines())
                    .filter(|line| line.contains(r#""cat":"process""#))
                    .map(|line| line.split('"').nth(3).unwrap().to_owned())
                    .collect();
                starts
            })
            .collect();
        names.sort();
        names
    };
    assert_eq!(processes("probes-at-once", 4), processes("probes-alone", 1));
}

/// Contract: subrosa runs on a thread of its own, with one stack size on each host, so a build needs no stack of the
/// main thread. Catches a root on the main thread, whose stack a debug build of subrosa overflows on Windows. Oracle:
/// the fixture builds with a main-thread stack of 256 KiB, less than a debug root needs.
#[cfg(unix)]
#[test]
fn a_build_needs_no_stack_of_the_main_thread() {
    let scratch = Scratch::new("stack");
    let sr = scratch.command(&["build"]);
    // The limit of `sh` sets the stack of the main thread of the program that it starts.
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", "ulimit -s 256 && exec \"$0\" \"$@\""])
        .arg(sr.get_program())
        .args(sr.get_args())
        .current_dir(sr.get_current_dir().unwrap())
        .env_clear()
        .envs(sr.get_envs().filter_map(|(name, value)| Some((name, value?))));
    let built = command.output().unwrap();
    assert_eq!(
        (built.status.code(), summary(&built)),
        (Some(0), "profile=dev · 2 compiled, 0 reused\n".to_owned()),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
}

/// Contract: a human build opens with its release and ends with one summary line, which counts executed actions and
/// reused results. A compile error prints the errors of rustc, then SR5003 with each crate that had errors, and the
/// build exits with code 1. Failed actions leave no output directory. The flush of each operation removes its mark. The
/// machine key `jobs` takes a whole number from 1 to 4096, and another value is SR1016. A failed compile or
/// build-script run of a dependency names its path in the build. The summary must count reused results and name failed
/// actions. It omitted a failed script. For E0369 (`&str + {integer}`), `app` fails and `util` reuses its result.
/// On the second script failure, the build reuses the executable and runs it again. The skipped crates did not fail.
#[test]
fn a_build_counts_its_work_and_a_compile_error_leaves_no_result() {
    let scratch = Scratch::new("errors");
    for jobs in ["0", "4097", "two"] {
        let stderr = String::from_utf8(scratch.sr(&["build", "--set", &format!("jobs={jobs}")]).stderr).unwrap();
        let error = format!("error[SR1016]: `jobs` takes a whole number from 1 to 4096, not `{jobs}`\n");
        assert!(stderr.starts_with(&error), "{stderr}");
    }
    let first = scratch.sr(&["build", "--set", "jobs=1"]);
    let rows = unwaited(&String::from_utf8_lossy(&first.stderr));
    assert_eq!(rows.lines().count(), 1, "{rows}");
    assert!(
        rows.starts_with("build        passed ") && rows.ends_with("2 units compiled\n"),
        "{rows}"
    );
    assert_eq!(first.status.code(), Some(0));
    assert_eq!(summary(&first), "profile=dev · 2 compiled, 0 reused\n");
    flushed::flushed(&scratch.0.join("store"));
    let warm = scratch.sr(&["build"]);
    let rows = unwaited(&String::from_utf8_lossy(&warm.stderr));
    assert_eq!(rows.lines().count(), 1, "{rows}");
    assert!(
        rows.starts_with("build        passed ") && rows.ends_with("2 units reused\n"),
        "{rows}"
    );
    assert_eq!(summary(&warm), "profile=dev · 0 compiled, 2 reused\n");
    let published = scratch.outputs();
    scratch.write("app/src/main.rs", "fn main() {\n    let _ = util::greet() + 1;\n}\n");
    let failed = scratch.sr(&["build"]);
    assert_eq!(failed.status.code(), Some(1));
    let stderr = unwaited(&String::from_utf8_lossy(&failed.stderr));

    assert!(
        stderr
            .lines()
            .any(|line| line == "error[E0369]: cannot add `{integer}` to `&str`"),
        "{stderr}"
    );
    assert!(
        stderr.ends_with(
            "error[SR5003]: build failed · 1 crate had errors (app)\nRun `sr explain SR5003` for the explanation.\n"
        ),
        "{stderr}"
    );
    assert_eq!(scratch.outputs(), published);
    let json = String::from_utf8(scratch.sr(&["build", "--format", "json"]).stdout).unwrap();
    let build = r#"{"type":"build","profile":"dev","compiled":1,"reused":1,"failed":["app"]}"#;
    assert_eq!(records(&json, "build"), [build], "{json}");
    flushed::flushed(&scratch.0.join("store"));
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{}\", util::greet());\n}\n",
    );
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[deps]\nleaf = { path = \"../leaf\" }\n",
    );
    scratch.write(
        "leaf/Cargo.toml",
        "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    scratch.write("leaf/src/lib.rs", "pub fn leaf() -> u8 {\n    \"no\"\n}\n");
    let failed = scratch.sr(&["check", "-p", "app"]);
    let stderr = String::from_utf8_lossy(&failed.stderr);
    let path = "  = note: `leaf` is a dependency: app → util → leaf\n";
    assert!(
        stderr.ends_with(&format!(
            "error[SR5003]: build failed · 1 crate had errors (leaf)\n{path}Run `sr explain SR5003` for the explanation.\n"
        )),
        "{stderr}"
    );
    scratch.write("leaf/src/lib.rs", "pub fn leaf() -> u8 {\n    1\n}\n");
    scratch.write("leaf/build.rs", "fn main() {\n    std::process::exit(3);\n}\n");
    let failed = scratch.sr(&["check", "-p", "app"]);
    let stderr = String::from_utf8_lossy(&failed.stderr);
    let script = "error[SR5009]: the build script of `leaf` failed: it exited with code 3\n";
    assert!(stderr.contains(script) && stderr.contains(path), "{stderr}");
    let failed = scratch.sr(&["check", "--format", "json", "-p", "app"]);
    let json = String::from_utf8(failed.stdout).unwrap();
    let build = r#"{"type":"build","profile":"dev","compiled":1,"reused":1,"failed":["build-script-build"]}"#;
    assert_eq!(records(&json, "build"), [build], "{json}");
    assert_eq!(failed.status.code(), Some(1), "{json}");
    assert!(
        json.contains(r#""code":"SR5009""#) && !json.contains(r#""code":"SR5003""#),
        "{json}"
    );
}

/// Contract: each unit whose target holds the condition of a root `[target]`
/// entry takes its flags after the `rustflags` of its profile, a host unit on the host, and the run of a build script
/// gets them in `CARGO_ENCODED_RUSTFLAGS`. An entry of another target reaches no unit. The flags are in the key: a
/// change compiles each crate again, and a second worktree reuses each compile. The build script of a member gets the
/// path of its worktree, so it runs once in each one. Catches an entry out of the state of the
/// load (the change compiles nothing), a condition that is not evaluated (`--no-entry` on the host), and target flags
/// before those of the profile. Oracle: the rules above, by hand: three compiles and one run.
#[test]
fn a_target_table_scopes_its_flags() {
    let scratch = Scratch::new("target-flags");
    let pin = pinned::channel();
    let root = |flags: &str| {
        format!(
            "[workspace]\nmembers = [\"util\", \"app\"]\n\n[toolchain]\nchannel = \"{pin}\"\n\n[profile.dev]\n\
             rustflags = [\"-C\", \"force-unwind-tables=yes\"]\n\n[target.\"cfg(all())\"]\nrustflags = [{flags}]\n\n\
             [target.wasm32-unknown-unknown]\nrustflags = [\"-C\", \"link-arg=--no-entry\"]\n"
        )
    };
    let mangling = "\"-C\", \"symbol-mangling-version=v0\"";
    scratch.write("subrosa.toml", &root(mangling));
    scratch.write("util/build.rs", "fn main() {}\n");
    let plan = String::from_utf8(scratch.sr(&["build", "--plan", "--explain"]).stdout).unwrap();
    let compiles: Vec<&str> = (plan.lines())
        .filter(|line| line.starts_with("action ") && line.contains(": {rustc} "))
        .collect();
    assert_eq!(compiles.len(), 3, "{plan}");
    for compile in compiles {
        assert!(
            compile.contains(" -C force-unwind-tables=yes -C symbol-mangling-version=v0 "),
            "{compile}"
        );
    }
    assert!(!plan.contains("--no-entry"), "{plan}");
    let encoded = " CARGO_ENCODED_RUSTFLAGS=-C\u{1f}force-unwind-tables=yes\u{1f}-C\u{1f}symbol-mangling-version=v0 ";
    assert!(plan.contains(encoded), "{plan}");
    let built = scratch.sr(&["build"]);
    assert_eq!(summary(&built), "profile=dev · 4 compiled, 0 reused\n");
    scratch.write("subrosa.toml", &root(""));
    assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 4 compiled, 0 reused\n");
    scratch.write("subrosa.toml", &root(mangling));
    assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 0 compiled, 4 reused\n");
    let two = scratch.0.join("two");
    for file in [
        "subrosa.toml",
        "util/subrosa.toml",
        "util/build.rs",
        "util/src/lib.rs",
        "app/subrosa.toml",
        "app/src/main.rs",
    ] {
        let to = file.split('/').fold(two.clone(), |path, part| path.join(part));
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(scratch.0.join(file), to).unwrap();
    }
    let copied = scratch.command(&["build"]).current_dir(&two).output().unwrap();
    assert_eq!(summary(&copied), "profile=dev · 1 compiled, 3 reused\n");
}

/// Contract: a `--cfg` of a root `[target]` entry is a legacy form. It reaches each crate of the target, as `RUSTFLAGS`
/// of Cargo gives it: a compile, the platform condition of a dependency, and the `CARGO_CFG_<NAME>` of a build script.
/// Each compile also expects it, so rustc reports no unexpected cfg. Each build warns once with SR1023 for each cfg.
/// Catches a compile with no `--check-cfg`, SR1015 in place of the legacy form, a walk that does not take the cfg or its
/// value (`leaf` does not apply, so `util` fails), and a build script with no `CARGO_CFG_FIXTURE_UNSTABLE` or with a
/// `CARGO_CFG_FIXTURE_BACKEND` without its value. Oracle: the Cargo table, by hand: `app` prints the value of `leaf`.
#[test]
fn a_legacy_cfg_reaches_each_crate_and_warns() {
    let scratch = Scratch::new("legacy-cfg");
    let root = manifest(
        &["util", "app"],
        "\n[target.\"cfg(all())\"]\nrustflags = [\"--cfg\", \"fixture_unstable\", '--cfg=fixture_backend=\"serial\"']\n",
    );
    scratch.write("subrosa.toml", &root);
    let util = "[package]\nname = \"util\"\n\n[cfg]\nfixture_unstable = []\nfixture_backend = [\"serial\"]\n\n\
                [deps.leaf]\npath = \"../leaf\"\n\
                when = 'cfg(all(fixture_unstable, fixture_backend = \"serial\"))'\n";
    scratch.write("util/subrosa.toml", util);
    scratch.write(
        "util/src/lib.rs",
        "#[cfg(all(fixture_unstable, fixture_backend = \"serial\"))]\npub fn extra() -> u8 {\n    leaf::one()\n}\n",
    );
    let script = "fn main() {\n    assert!(std::env::var_os(\"CARGO_CFG_FIXTURE_UNSTABLE\").is_some());\n    \
                  assert_eq!(std::env::var(\"CARGO_CFG_FIXTURE_BACKEND\").unwrap(), \"serial\");\n}\n";
    scratch.write("util/build.rs", script);
    scratch.write(
        "leaf/Cargo.toml",
        "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    scratch.write("leaf/src/lib.rs", "pub fn one() -> u8 {\n    1\n}\n");
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    #[cfg(fixture_backend = \"serial\")]\n    println!(\"{}\", util::extra());\n}\n",
    );
    let run = scratch.sr(&["run"]);
    assert_eq!(
        (run.status.code(), String::from_utf8_lossy(&run.stdout).as_ref()),
        (Some(0), "1\n")
    );
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(!stderr.contains("unexpected"), "{stderr}");
    let warning = "warning[SR1023]: `--cfg fixture_unstable` of `[target.\"cfg(all())\"]` reaches each crate\n  \
                   = note: each crate of a target where the entry holds compiles with it, so no crate shares its \
                   result with another project\n  \
                   = note: subrosa removes the legacy form `--cfg <name>` in `[target.\"<platform>\"] rustflags` one \
                   year after v1\n  \
                   = help: write `x = { cfg = [\"fixture_unstable\"] }` on the entry of each package `x` that reads \
                   the cfg: only those crates and their dependents compile with it, so each other crate shares its \
                   result with each project of the machine\n";
    assert_eq!(stderr.matches("[SR1023]").count(), 2, "{stderr}");
    assert!(stderr.contains(warning), "{stderr}");
    assert!(
        stderr.contains(r#"write `x = { cfg = ["fixture_backend=\"serial\""] }`"#),
        "{stderr}"
    );
}

/// Contract: the `cfg` list of an artifact entry reaches each crate of its program, as `RUSTFLAGS` do in a Cargo build of
/// the program alone: a compile, the platform condition of a dependency, and the `CARGO_CFG_<NAME>` of a build script.
/// Each entry gives its own program, and a library that the package of the entry links takes no cfg of it. Catches a list
/// that stops at the package of the entry, and one program, or one run of a build script, for both entries. Oracle: the
/// fixture, by hand.
#[test]
fn the_cfgs_of_an_artifact_entry_reach_its_whole_program() {
    let scratch = Scratch::new("program-cfg");
    scratch.root(&["util", "probe", "app"], "");
    let package = |name: &str| format!("[package]\nname = \"{name}\"\n\n[cfg]\nchip = [\"arm\", \"x64\"]\n");
    scratch.write("util/subrosa.toml", &package("util"));
    let script = "fn main() {\n    let chip = std::env::var(\"CARGO_CFG_CHIP\").unwrap_or_default();\n    \
                  println!(\"cargo::rustc-env=CHIP={chip}\");\n}\n";
    scratch.write("util/build.rs", script);
    scratch.write(
        "util/src/lib.rs",
        "pub fn show() {\n    println!(\"{} {}\", env!(\"CHIP\"), cfg!(chip = \"x64\"));\n}\n",
    );
    let deps = "\n[deps]\nutil = true\nleaf = { path = \"../leaf\", when = 'cfg(chip = \"x64\")' }\n";
    scratch.write("probe/subrosa.toml", &(package("probe") + deps));
    let probe = "fn main() {\n    util::show();\n    #[cfg(chip = \"x64\")]\n    println!(\"{}\", leaf::NAME);\n}\n";
    scratch.write("probe/src/main.rs", probe);
    scratch.write(
        "leaf/Cargo.toml",
        "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    scratch.write("leaf/src/lib.rs", "pub const NAME: &str = \"leaf\";\n");
    let app = "[package]\nname = \"app\"\n\n[deps]\nutil = true\n\
               arm = { member = \"probe\", artifact = \"bin\", cfg = ['chip=\"arm\"'] }\n\
               x64 = { member = \"probe\", artifact = \"bin\", cfg = ['chip=\"x64\"'] }\n";
    scratch.write("app/subrosa.toml", app);
    let app = "fn main() {\n    util::show();\n    \
               for program in [env!(\"CARGO_BIN_FILE_ARM_probe\"), env!(\"CARGO_BIN_FILE_X64_probe\")] {\n        \
               assert!(std::process::Command::new(program).status().unwrap().success());\n    }\n}\n";
    scratch.write("app/src/main.rs", app);
    let run = scratch.sr(&["run", "-p", "app"]);
    let printed = String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n");
    let errors = String::from_utf8_lossy(&run.stderr);
    assert_eq!(printed, " false\narm false\nx64 true\nleaf\n", "{errors}");
}

/// Contract (overview §12.5, Configuration): `--set store=<relative path>` names a directory below the working
/// directory, and each process of a build, which runs in another directory, writes into it. Catches a relative store
/// that reaches rustc and the flush as relative: rustc then cannot write its dep-info, and the build fails with SR5002.
/// Oracle: the directory `.store` of the workspace, by hand.
#[test]
fn a_relative_store_is_below_the_working_directory() {
    let scratch = Scratch::new("relative-store");
    let output = scratch.sr(&["--set", "store=.store", "build"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(scratch.0.join(".store").is_dir());
    assert!(!scratch.0.join("store").exists());
}

/// Contract: a workspace inside the directory of another one keeps a state of its own, and the state of the other one
/// stays. Catches a save that discards the state of an enclosing workspace, whose next build then keys each action
/// again. Oracle: the event log of the last build that ran, because a warm no-op writes none.
#[test]
fn a_workspace_inside_another_keeps_the_state_of_both() {
    let scratch = Scratch::new("nested");
    assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 2 compiled, 0 reused\n");
    let inner = scratch.0.join("inner");
    for file in [
        "subrosa.toml",
        "util/subrosa.toml",
        "util/src/lib.rs",
        "app/subrosa.toml",
        "app/src/main.rs",
    ] {
        let to = file.split('/').fold(inner.clone(), |path, part| path.join(part));
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(scratch.0.join(file), to).unwrap();
    }
    let built = scratch.command(&["build"]).current_dir(&inner).output().unwrap();
    assert_eq!(summary(&built), "profile=dev · 0 compiled, 2 reused\n");
    assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 0 compiled, 2 reused\n");
    let timings = String::from_utf8(scratch.sr(&["query", "timings", "--format", "json"]).stdout).unwrap();
    let timings = timings.lines().next().unwrap();
    assert!(timings.contains("\"compiled\":2,\"reused\":0,"), "{timings}");
}

/// Contract: a cold build in each store gives each action the same result key, and each library the same tree. One
/// exception is a linked binary with unpacked debug information: it names its objects (macOS) or its `.dwo` files
/// (Linux) by their path in its store, because a debugger reads them there
/// (`each_run_of_a_binary_in_one_store_gives_one_tree`). The other is an incremental Linux compile with debug
/// information ([`Scratch::repeatable`]). Catches an incremental library whose archive keeps the random invocation
/// suffix of each object, and an MSVC object that names the path of its output directory: no store can then take the
/// result of another. Oracle: each action key holds only its sources and toolchain. `sr test` and a release build with
/// line tables give seven actions: the tracer, `util`, the unit test and the test `main` of `util`, the unit test of
/// `app`, and the release builds of `util` and `app`. Reuse is off: the key of the pass of a case holds the digest of
/// its binary, which names its objects by their paths in the store on macOS.
#[test]
fn two_cold_stores_give_each_action_one_key_and_one_tree() {
    let scratch = Scratch::new("stable");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write(
        "subrosa.toml",
        &format!("{root}\n[profile.release]\ndebug = \"line-tables\"\n\n[test]\nreuse = false\n"),
    );
    scratch.repeatable();
    let test = "#[test]\nfn greets() {\n    assert_eq!(util::greet(), \"hi\");\n}\n";
    scratch.write("util/tests/main.rs", test);
    let built = |store: &str| -> (Vec<String>, Vec<Vec<(String, String)>>) {
        let dir = scratch.0.join(store);
        let set = format!("store={}", dir.display());
        for args in [&["test"][..], &["build", "--release"]] {
            let output = scratch
                .command(&[&["--set", &set][..], args].concat())
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        }
        stored_outputs(&dir)
    };
    let left = built("store");
    assert!(left.0.len() == 7 && left.1.len() > 2, "{left:?}");
    assert_eq!(left, built("another/store"));
}

/// Contract: on one machine, each run of one action in one store gives one tree. Two concurrent release builds after
/// the outputs, the state, and the invocation records go give each output directory the same name and tree, and no
/// SR5005. A build after the invocation records go again, as after a kill between the two records of a run, runs each
/// action again in another directory with no SR5005: a binary that names its objects or `.dwo` files there has
/// another tree by design. Catches a temporary or private path, a time, or a random object name in a library, a linked
/// binary, its PDB, or its debug map, two concurrent operations that both run one action, and a false SR5005. Oracle:
/// The sorted result names and comparable output trees of a store.
pub(super) fn stored_outputs(dir: &Path) -> (Vec<String>, Vec<Vec<(String, String)>>) {
    let results = (entries(dir).into_iter())
        .find(|path| path.file_name().unwrap().to_string_lossy().starts_with("results-v"))
        .unwrap();
    let names = (entries(&results).into_iter())
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    let holds = |tree: &[(String, String)], ends: &[&str]| {
        (tree.iter()).any(|(name, _)| ends.iter().any(|end| name.ends_with(end)))
    };
    let mut trees: Vec<_> = (entries(&dir.join("out")).iter().map(|out| tree(out)))
        .filter(|tree| holds(tree, &[".rlib"]) || !holds(tree, &[".o", ".dwo"]))
        .collect();
    trees.sort();
    (names, trees)
}

/// the SHA-256 of each file of the first build.
#[test]
fn each_run_of_a_binary_in_one_store_gives_one_tree() {
    let scratch = Scratch::new("one-tree");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write(
        "subrosa.toml",
        &format!("{root}\n[profile.release]\ndebug = \"line-tables\"\n"),
    );
    let store = scratch.0.join("store");
    let trees = || -> Vec<(PathBuf, Vec<(String, String)>)> {
        (entries(&store.join("out")).into_iter())
            .map(|dir| (dir.clone(), tree(&dir)))
            .collect()
    };
    let build = || (scratch.command(&["build", "--release"]).stderr(Stdio::piped()).spawn()).unwrap();
    let waited = |child: std::process::Child| String::from_utf8(child.wait_with_output().unwrap().stderr).unwrap();
    let mut stderr = vec![waited(build())];
    let first = trees();
    assert!(first.len() > 2, "{stderr:?}");
    let forget = || {
        for path in entries(&store) {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name == "state" || name.starts_with("invocations-v") {
                fs::remove_dir_all(path).unwrap();
            }
        }
    };
    forget();
    for (dir, _) in &first {
        subrosa::sys::fs::remove_protected(dir).unwrap();
    }
    stderr.extend([build(), build()].map(waited));
    assert!(
        stderr
            .iter()
            .all(|text| text.contains("profile release") && !text.contains("SR5005")),
        "{stderr:#?}"
    );
    assert_eq!(trees(), first);
    forget();
    let again = waited(build());
    assert!(
        again.contains("profile release") && !again.contains("SR5005"),
        "{again}"
    );
}

pub(super) fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = (fs::read_dir(dir).unwrap())
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    entries
}

/// The relative name and the SHA-256 of each file below the directory `dir`, sorted.
pub(super) fn tree(dir: &Path) -> Vec<(String, String)> {
    let (mut files, mut dirs) = (Vec::new(), vec![dir.to_path_buf()]);
    while let Some(at) = dirs.pop() {
        for path in entries(&at) {
            match path.is_dir() {
                true => dirs.push(path),
                false => {
                    let name = path.strip_prefix(dir).unwrap().to_string_lossy().into_owned();
                    let digest = subrosa::digest::Sha256::of(&fs::read(&path).unwrap())
                        .hex()
                        .digits(64)
                        .to_owned();
                    files.push((name, digest));
                }
            }
        }
    }
    files.sort();
    files
}

/// Contract: a build takes a result record only when its output directory lists. It removes a record whose directory
/// is gone, because the record of a key that exists wins. Catches a record taken with no check of its directory (rustc
/// then cannot find `util`, or a traced process cannot load the tracer), and an outcome that keeps the listing that
/// its build read before the compile made the directory again, so that the next build keys each action again. Oracle:
/// the fixture, with the output directories of `util` and the tracer removed by hand, and the event log of the last
/// build that ran, because a warm no-op writes none.
#[test]
fn a_record_whose_output_went_runs_its_action_again() {
    let scratch = Scratch::new("gone");
    assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 2 compiled, 0 reused\n");
    // The output directory that holds a file whose name starts with `name`.
    let holding = |name: &str| {
        let dirs = fs::read_dir(scratch.0.join("store/out")).unwrap().flatten();
        let holds = |dir: &PathBuf| {
            (fs::read_dir(dir).unwrap().flatten()).any(|file| file.file_name().to_string_lossy().starts_with(name))
        };
        dirs.map(|dir| dir.path()).find(holds).unwrap()
    };
    let app = scratch
        .0
        .join("target/debug")
        .join(format!("app{}", std::env::consts::EXE_SUFFIX));
    let tracer = format!("{}sr_tracer", std::env::consts::DLL_PREFIX);
    for (word, gone) in [("one", vec!["libutil", tracer.as_str()]), ("two", vec!["libutil"])] {
        for name in gone {
            drop(subrosa::sys::fs::remove_protected(&holding(name)));
        }
        let main = format!("fn main() {{\n    println!(\"{{}} {word}\", util::greet());\n}}\n");
        scratch.write("app/src/main.rs", &main);
        let built = scratch.sr(&["build"]);
        assert_eq!(
            summary(&built),
            "profile=dev · 2 compiled, 0 reused\n",
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        assert_eq!(
            Command::new(&app).output().unwrap().stdout,
            format!("hi {word}\n").into_bytes()
        );
    }
    assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 0 compiled, 2 reused\n");
    // The last event log is that of the third build. A build that keys its actions again writes one, with each action
    // reused.
    let timings = String::from_utf8(scratch.sr(&["query", "timings", "--format", "json"]).stdout).unwrap();
    let timings = timings.lines().next().unwrap();
    assert!(timings.contains("\"compiled\":2,\"reused\":0,"), "{timings}");
}
