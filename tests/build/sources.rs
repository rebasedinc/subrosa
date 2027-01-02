//! The sources of a build: registries, indexes, git, vendoring, and the private copies of dependency packages.

use super::Scratch;
use super::age;
use super::cargo;
use super::git;
use super::live;
#[cfg(not(windows))]
use super::macho;
use super::origin;
use super::pinned;
use super::summary;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

fn build_from_registry(scratch: &Scratch) -> std::process::Output {
    let index = format!("index={}", scratch.0.join("registry").display());
    scratch
        .command(&["build", "--set", &index])
        .current_dir(scratch.0.join("one"))
        .output()
        .unwrap()
}

fn built_app(scratch: &Scratch) -> std::process::Output {
    let built = build_from_registry(scratch);
    assert_eq!(
        built.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let ran = Command::new(scratch.0.join("one/target/debug/app")).output().unwrap();
    assert_eq!(ran.status.code(), Some(0), "{}", String::from_utf8_lossy(&ran.stderr));
    ran
}

pub(super) fn registry_line(name: &str, deps: &str, digit: char) -> String {
    format!(
        "{{\"name\":\"{name}\",\"vers\":\"1.0.0\",\"deps\":[{deps}],\"cksum\":\"{}\",\"features\":{{}},\
             \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
        digit.to_string().repeat(64)
    )
}

/// The lock of a project with the one member `util` and the toolchain pin of this repository, then `rest`. It leaves out
/// the patches of this repository, which no fixture declares.
pub(super) fn util_lock(rest: &str) -> String {
    let (pin, _) = include_str!("../../subrosa.lock").split_once("[member.").unwrap();
    let tables = pin.split_inclusive("\n\n").filter(|table| !table.starts_with("[patch"));
    let pin: String = tables.collect();
    format!("{pin}[member.util]\ndir = \"util\"\n{rest}")
}

pub(super) fn registry_tree(name: &str, digit: char) -> String {
    format!("store/src-v1/{name}-1.0.0-{}", digit.to_string().repeat(32))
}

/// An unlocked build must select a compatible release before it publishes a lock. Only the feature
/// `back` closes the cycle through `stem`. A package ban would also reject the valid newer release.
#[test]
fn an_active_cycle_changes_only_an_unlocked_build() {
    let scratch = Scratch::new("cycle");
    scratch.root(&["util"], "");
    let manifest = |version: &str| {
        scratch.write(
            "util/subrosa.toml",
            &format!(
                "[package]\nname = \"util\"\n[features]\nloopback = [\"twig/back\"]\n[deps]\ntwig = \"{version}\"\n"
            ),
        );
    };
    manifest("1");
    scratch.write("registry/config.json", r#"{"dl":"http://127.0.0.1:1/"}"#);
    let twig = r#"{"name":"twig","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}"#;
    let stem = r#"{"name":"stem","req":"^1","features":[],"optional":true,"default_features":true,"target":null,"kind":"normal"}"#;
    let old = registry_line("twig", "", '2').replace("\"features\":{}", r#""features":{"back":[]}"#);
    let new = registry_line("twig", stem, '3')
        .replace("1.0.0", "1.1.0")
        .replace("\"features\":{}", r#""features":{"back":["dep:stem"]}"#);
    // The store lacks 1.0.1. Its index entry repeats the same edge to stem.
    let middle = new.replace("1.1.0", "1.0.1").replace(&"3".repeat(64), &"4".repeat(64));
    scratch.write("registry/tw/ig/twig", &(old + &middle + &new));
    scratch.write("registry/st/em/stem", &registry_line("stem", twig, '1'));
    for (name, version, digit, tables) in [
        ("stem", "1.0.0", '1', "[dependencies]\ntwig = \"1\""),
        ("twig", "1.0.0", '2', "[features]\nback = []"),
        (
            "twig",
            "1.1.0",
            '3',
            "[features]\nback = [\"dep:stem\"]\n[dependencies]\nstem = { version = \"1\", optional = true }",
        ),
    ] {
        let tree = registry_tree(name, digit).replace("1.0.0", version);
        scratch.write(
            &format!("{tree}/Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2024\"\n{tables}\n"),
        );
        scratch.write(&format!("{tree}/src/lib.rs"), "");
    }
    let index = format!("index={}", scratch.0.join("registry").display());
    let build = |args: &[&str]| scratch.sr(&[&["build", "--offline", "--set", &index][..], args].concat());
    let lock = scratch.0.join("subrosa.lock");
    let read = || fs::read_to_string(&lock).unwrap();
    let active = ["--features", "util/loopback"];
    let cycle = |result: std::process::Output| {
        assert_eq!(result.status.code(), Some(1));
        let error = String::from_utf8(result.stderr).unwrap();
        assert!(error.contains("SR4002") && error.contains("`twig` → `stem`"), "{error}");
    };
    assert_eq!(build(&[]).status.code(), Some(0));
    let newest = read();
    assert!(newest.contains("[package.\"twig 1\"]\nversion = \"1.1.0\""), "{newest}");
    cycle(build(&["--locked", "--features", "util/loopback"]));
    assert_eq!(read(), newest);
    assert_eq!(build(&active).status.code(), Some(0));
    let compatible = read();
    assert!(
        compatible.contains("[package.\"twig 1\"]\nversion = \"1.0.0\""),
        "{compatible}"
    );
    manifest("=1.1.0");
    cycle(build(&active));
    assert_eq!(read(), compatible);
    fs::remove_file(&lock).unwrap();
    cycle(build(&active));
    assert!(!lock.try_exists().unwrap());
    manifest("1");
    assert_eq!(build(&active).status.code(), Some(0));
    assert_eq!(read(), compatible);
}

/// A build script can enumerate its environment without opening a file.
/// The directory names select opposite compiler outcomes in two workspaces with identical sources.
/// The fixture compares each path's first byte in a compiler assertion. Incorrect reuse hides E0080 in one
/// workspace.
#[test]
fn a_script_that_reads_its_workspace_from_the_environment_runs_in_each_workspace() {
    let scratch = Scratch::new("environment-origin");
    let base = scratch.0.parent().unwrap();
    let manifest = format!(
        "[package]\nname = \"origin\"\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    for (name, status) in [("from", 0), ("to", 1)] {
        let root = base.join(name);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("subrosa.toml"), &manifest).unwrap();
        fs::write(
            root.join("build.rs"),
            r#"fn main() {
    let dir = std::env::vars_os().find(|(name, _)| name == "CARGO_MANIFEST_DIR").unwrap().1;
    let producer = std::path::Path::new(&dir).ends_with("from");
    println!("cargo:rustc-env=PRODUCER={producer}");
}"#,
        )
        .unwrap();
        fs::write(
            root.join("src/lib.rs"),
            "const _: () = assert!(env!(\"PRODUCER\").as_bytes()[0] == b't');\n",
        )
        .unwrap();
        let answer = scratch.command(&["check"]).current_dir(root).output().unwrap();
        let stderr = String::from_utf8_lossy(&answer.stderr);
        assert_eq!(answer.status.code(), Some(status), "{stderr}");
        if status == 1 {
            assert!(stderr.contains("E0080"), "{stderr}");
        }
    }
}

/// Contract: a variable that a compile asks for is an input also when nothing sets it. Catches a crate that keeps the
/// answer of `option_env!`, or of its macro, after the root `[env]` gives the variable. Oracle: the entries, by hand.
#[test]
fn an_entry_of_env_reaches_each_compile_that_found_its_name_unset() {
    let scratch = Scratch::new("unset-variable");
    let expand = "#[proc_macro]\npub fn emit(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
                  let input = std::env::var(\"MACRO_INPUT\").unwrap_or(\"none\".to_owned());\n    \
                  proc_macro::TokenTree::from(proc_macro::Literal::string(&input)).into()\n}\n";
    scratch.write("util/src/lib.rs", expand);
    let kind = "[package]\nname = \"util\"\n\n[crates.util]\nkind = \"proc-macro\"\n";
    scratch.write("util/subrosa.toml", kind);
    let input = "pub const INPUT: Option<&str> = option_env!(\"CRATE_INPUT\");\n";
    scratch.write("app/src/lib.rs", input);
    let program = "fn main() {\n    println!(\"{} {}\", util::emit!(), app::INPUT.unwrap_or(\"none\"));\n}\n";
    scratch.write("app/src/main.rs", program);
    // Each entry changes one of the two crates, so neither one hides the other.
    for (entry, expected) in [
        ("", "none none"),
        ("\n[env]\nMACRO_INPUT = \"fast\"\n", "fast none"),
        ("\n[env]\nCRATE_INPUT = \"fast\"\n", "none fast"),
        ("", "none none"),
    ] {
        scratch.root(&["app", "util"], entry);
        let ran = scratch.sr(&["run"]);
        let printed = String::from_utf8_lossy(&ran.stdout);
        assert_eq!(
            printed.trim_end(),
            expected,
            "{entry}{}",
            String::from_utf8_lossy(&ran.stderr)
        );
    }
}

/// Contract (the record of a step): the store holds the name of each shell variable that a step asked for, and no value,
/// and no credential that `--set` gives for one run. Catches a secret that stays on disk after the build, in the result
/// of a script and in the state of the workspace. Oracle: the length that the script prints, by hand, shows that it got
/// the value. The value itself, in the bytes of each file of the store.
#[test]
fn no_file_of_the_store_holds_the_value_of_a_shell_variable() {
    let scratch = Scratch::new("kept-value");
    let script =
        "fn main() {\n    println!(\"cargo::rustc-env=LENGTH={}\", std::env::var(\"APP_TOKEN\").unwrap().len());\n}\n";
    scratch.write("app/build.rs", script);
    scratch.write("app/src/main.rs", "fn main() { println!(\"{}\", env!(\"LENGTH\")); }\n");
    let value = "a value of one shell only";
    let set = format!("env.APP_TOKEN=\"{value}\"");
    let [mut shell, given] = [&["run"][..], &["--set", &set, "run"]].map(|args| scratch.command(args));
    shell.env("APP_TOKEN", value);
    for mut command in [shell, given] {
        let ran = command.output().unwrap();
        let printed = String::from_utf8_lossy(&ran.stdout);
        assert_eq!(printed.trim_end(), "25", "{}", String::from_utf8_lossy(&ran.stderr));
    }
    let (mut dirs, mut holders) = (vec![scratch.0.join("store")], Vec::new());
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                dirs.push(path);
            } else if String::from_utf8_lossy(&fs::read(&path).unwrap_or_default()).contains(value) {
                holders.push(path);
            }
        }
    }
    assert_eq!(holders, Vec::<PathBuf>::new());
}

/// Contract (the environment of Cargo): a build script gets the home of the user from the host, `HOME` on Unix and
/// `USERPROFILE` on Windows, and the homes of Cargo and rustup, as below Cargo. They are the defaults when the host sets
/// none, as rustup gives them to Cargo, so a build below Cargo reuses each result of a shell. Catches a script that
/// finds no home directory: risc0-build 5.0.0-rc.1 panics with "Could not determine home directory".
/// Catches a nested `rustup run nightly` that finds no toolchain, because the image `rust:1` keeps both homes in
/// `/usr/local`. Catches scripts that run again below Cargo. Oracle: the homes of the host, as literals in the script.
#[test]
fn a_build_script_gets_the_homes_of_the_user() {
    let scratch = Scratch::new("script-home");
    let user = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = PathBuf::from(std::env::var_os(user).unwrap());
    let homes = |base: &Path, [cargo, rustup]: [&str; 2]| {
        [
            (user, home.clone()),
            ("CARGO_HOME", base.join(cargo)),
            ("RUSTUP_HOME", base.join(rustup)),
        ]
    };
    let script = |homes: &[(&str, PathBuf)]| {
        let equal = |(name, home): &(&str, PathBuf)| {
            format!(
                "    assert_eq!(std::env::var(\"{name}\").unwrap(), r\"{}\");\n",
                home.display()
            )
        };
        let checks: String = homes.iter().map(equal).collect();
        scratch.write("build.rs", &format!("fn main() {{\n{checks}}}\n"));
    };
    let check = |homes: &[(&str, PathBuf)]| {
        let answer = scratch
            .command(&["check"])
            .envs(homes.iter().cloned())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&answer.stderr);
        assert_eq!(answer.status.code(), Some(0), "{stderr}");
        summary(&answer)
    };
    scratch.write("src/lib.rs", "");
    let manifest = format!(
        "[package]\nname = \"sample\"\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &manifest);
    let defaults = homes(&home, [".cargo", ".rustup"]);
    script(&defaults);
    check(&[]);
    assert_eq!(check(&defaults), "profile=dev · 0 compiled, 3 reused\n");
    let elsewhere = homes(&scratch.0, ["cargo", "rustup"]);
    script(&elsewhere);
    check(&elsewhere);
}

/// The value of the variable `SR_VALUE` in the environment of a program that reads no variable by its name.
const LISTED: &str = r#"std::env::vars_os().find(|(name, _)| name == "SR_VALUE").map_or("absent".to_owned(), |(_, value)| value.into_string().unwrap())"#;

/// The program of `scratch`, whose manifest has the sections `rest`, prints the value of `SR_VALUE` after the root `[env]`
/// adds, changes, and removes that variable. Oracle: the values, by hand.
fn prints_each_value(scratch: &Scratch, rest: &str) {
    for (setting, expected) in [
        ("", "absent\n"),
        ("SR_VALUE = 'a'", "a\n"),
        ("SR_VALUE = 'b'", "b\n"),
        ("", "absent\n"),
    ] {
        scratch.write(
            "subrosa.toml",
            &format!(
                "[package]\nname = \"sample\"\n[toolchain]\nchannel = \"{}\"\n{rest}[env]\n{setting}\n",
                pinned::channel()
            ),
        );
        let answer = scratch.sr(&["run"]);
        let stderr = String::from_utf8_lossy(&answer.stderr);
        assert_eq!(answer.status.code(), Some(0), "{stderr}");
        assert_eq!(String::from_utf8_lossy(&answer.stdout), expected, "{stderr}");
    }
}

/// Contract: a build script can list its environment, so a changed variable of the project reaches its output.
#[test]
fn a_build_script_sees_a_changed_project_variable_in_its_environment() {
    let scratch = Scratch::new("script-lists-env");
    scratch.write("src/main.rs", "fn main() { println!(\"{}\", env!(\"VALUE\")); }\n");
    let script = format!("fn main() {{\n    println!(\"cargo::rustc-env=VALUE={{}}\", {LISTED});\n}}\n");
    scratch.write("build.rs", &script);
    prints_each_value(&scratch, "");
}

/// A build script can list its environment to choose up to two workers. A new limit must reach the program.
/// Catches stale output after a change to `-j` and a redundant compile when the worker count stays the same.
#[test]
fn own_machine_a_build_script_sees_the_current_job_limit() {
    let scratch = Scratch::new("script-jobs");
    scratch.root(&["app"], "");
    scratch.write("app/subrosa.toml", "[package]\nname = \"app\"\n");
    scratch.write("app/src/main.rs", r#"fn main() { print!("{}", env!("WORKERS")); }"#);
    scratch.write(
        "app/build.rs",
        r#"fn main() {
    let (_, jobs) = std::env::vars_os().find(|(name, _)| name == "NUM_JOBS").unwrap();
    let workers = jobs.to_str().unwrap().parse::<usize>().unwrap().min(2);
    println!("cargo::rustc-env=WORKERS={}", workers);
}"#,
    );
    for (jobs, workers, compiled) in [
        ("1", "1", 3),
        ("2", "2", 2),
        ("2", "2", 0),
        ("3", "2", 1),
        ("1", "1", 0),
    ] {
        let built = scratch
            .command(&["build", "-j", jobs])
            .env("NUM_JOBS", "7")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&built.stderr);
        assert_eq!(built.status.code(), Some(0), "{stderr}");
        assert_eq!(word_printed(&scratch.0), workers, "-j {jobs}: {stderr}");
        assert_eq!(summary(&built), finished(compiled), "-j {jobs}");
    }
}

/// Contract: a proc macro can list its environment, so a changed variable of the project reaches each expansion. Catches
/// a compile that keys only the variables that it reads by their names.
#[test]
fn a_macro_sees_a_changed_project_variable_in_its_environment() {
    let scratch = Scratch::new("macro-lists-env");
    scratch.write("src/main.rs", "fn main() { println!(\"{}\", m::value!()); }\n");
    scratch.write(
        "m/subrosa.toml",
        "[package]\nname = \"m\"\n\n[crates.m]\nkind = \"proc-macro\"\n",
    );
    scratch.write(
        "m/src/lib.rs",
        &format!(
            "#[proc_macro]\npub fn value(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{\n    \
             format!(\"{{:?}}\", {LISTED}).parse().unwrap()\n}}\n"
        ),
    );
    prints_each_value(&scratch, "[deps]\nm = true\n[workspace]\nmembers = [\"m\"]\n");
}

/// Contract: a linker that is a shell script names no variable that it reads. So a changed variable of the project links
/// each program again, with a script of the project and with one of the host, such as the `clang` of the Android NDK. A
/// second worktree takes the program of the script of the host. It links its own with the script of the project, which
/// can use its own path. Catches a program with an old value, one with the path of another worktree, and a second link
/// for the plugin that GNU ld loads. Oracle: the values and the path in the run path that the script gives the program.
#[cfg(unix)]
#[test]
fn a_linker_script_sees_a_changed_project_variable_in_its_environment() {
    use std::os::unix::fs::PermissionsExt;

    let gnu = if cfg!(target_os = "linux") { " -fuse-ld=bfd" } else { "" };
    let script = format!("#!/bin/sh\nexec cc \"$@\"{gnu} -Wl,-rpath,\"/listed-${{SR_VALUE-absent}}/$0\"\n");
    let program = r#"m::nothing!();
fn main() {
    let program = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    let program = String::from_utf8_lossy(&program);
    let given = ["absent", "a", "b"].into_iter().find(|value| program.contains(&format!("/listed-{value}/")));
    println!("{}", given.unwrap());
}
"#;
    for (name, project) in [("project-linker", true), ("host-linker", false)] {
        let trees = [name, "other"].map(Scratch::new);
        let host = trees[0].0.with_extension("cc.sh");
        let linker = if project { Path::new("tools/cc.sh") } else { &host };
        for tree in &trees {
            let link = tree.0.join(linker);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            fs::write(&link, &script).unwrap();
            fs::set_permissions(&link, fs::Permissions::from_mode(0o755)).unwrap();
            tree.write("src/main.rs", program);
            tree.write(
                "m/subrosa.toml",
                "[package]\nname = \"m\"\n\n[crates.m]\nkind = \"proc-macro\"\n",
            );
            let nothing = "pub fn nothing(_: proc_macro::TokenStream) -> proc_macro::TokenStream";
            tree.write(
                "m/src/lib.rs",
                &format!("#[proc_macro]\n{nothing} {{\n    Default::default()\n}}\n"),
            );
        }
        let target = format!("[target.{}]\nlinker = {linker:?}\n", super::support::host());
        let rest = format!("[deps]\nm = true\n[workspace]\nmembers = [\"m\"]\n{target}");
        prints_each_value(&trees[0], &rest);
        let manifest = fs::read_to_string(trees[0].0.join("subrosa.toml")).unwrap();
        trees[1].write("subrosa.toml", &manifest);
        let built = trees[0].command(&["build"]).current_dir(&trees[1].0).output().unwrap();
        let work = if project {
            "2 compiled, 0 reused"
        } else {
            "0 compiled, 2 reused"
        };
        assert_eq!(summary(&built), format!("profile=dev · {work}\n"));
        let program = fs::read(trees[1].0.join("target/debug/sample")).unwrap();
        let link = fs::canonicalize(&trees[1].0).unwrap().join(linker);
        assert!(String::from_utf8_lossy(&program).contains(&format!("/listed-absent/{}", link.display())));
    }
}

/// A shared store must preserve the origin of an input from rustc or a build script.
/// The first workspace changes its byte to 6. Only a relative include in the second workspace still reads 7.
/// The fixture sets the saved inputs to bytes 6 and 7. A build that forgets which workspace owns a read
/// validates the wrong result.
#[test]
fn a_second_workspace_validates_where_a_compiler_or_build_script_read() {
    let first = Scratch::new("source-origin");
    let second = Scratch::new("other-origin");
    let data = "util/src/value";
    first.write(data, "7");
    second.write(data, "7");
    let original = fs::canonicalize(first.0.join(data)).unwrap();
    let check = ["check", "-p", "util"];
    for (path, script) in [
        (Path::new("value"), false),
        (original.as_path(), false),
        (original.as_path(), true),
    ] {
        first.write(data, "7");
        for workspace in [&first, &second] {
            if script {
                let generator = format!(
                    r#"use std::io::Read;
fn main() {{
    let mut byte = [0];
    std::fs::File::open({path:?}).unwrap().read_exact(&mut byte).unwrap();
    println!("cargo:rustc-env=READ_BYTE={{}}", char::from(byte[0]));
}}
"#
                );
                workspace.write("util/build.rs", &generator);
                workspace.write(
                    "util/src/lib.rs",
                    "const _: () = assert!(env!(\"READ_BYTE\").as_bytes()[0] == b'7');\n",
                );
            } else {
                workspace.write(
                    "util/src/lib.rs",
                    &format!("const _: () = assert!(include_bytes!({path:?})[0] == b'7');\n"),
                );
            }
        }
        assert_eq!(first.sr(&check).status.code(), Some(0));
        first.write(data, "6");
        let answer = first.command(&check).current_dir(&second.0).output().unwrap();
        let stderr = String::from_utf8_lossy(&answer.stderr);
        if path.is_absolute() {
            assert_eq!(answer.status.code(), Some(1), "{stderr}");
            assert!(stderr.contains("E0080"), "{stderr}");
        } else {
            assert_eq!(answer.status.code(), Some(0), "{stderr}");
            assert_eq!(summary(&answer), "profile=dev · 0 compiled, 1 reused\n");
        }
    }
}

/// Writes the workspace `root`, whose program prints the text of a file of the run directory of its build script.
/// The script writes `same` to `word.txt` in its output directory, and gives the compile the path of that file, which
/// the program holds through `env!`. The script runs again when `seed.txt` changes, and gives the same output.
fn word_program(root: &Path) {
    let manifest = format!(
        "[package]\nname = \"app\"\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    let script = r#"fn main() {
    let file = std::path::Path::new(&std::env::var_os("OUT_DIR").unwrap()).join("word.txt");
    std::fs::write(&file, "same").unwrap();
    println!("cargo::rerun-if-changed=seed.txt");
    println!("cargo::rustc-env=WORD_FILE={}", file.to_str().unwrap());
}"#;
    let program = "fn main() {\n    print!(\"{}\", std::fs::read_to_string(env!(\"WORD_FILE\")).unwrap());\n}\n";
    fs::create_dir_all(root.join("src")).unwrap();
    for (file, text) in [
        ("subrosa.toml", manifest.as_str()),
        ("build.rs", script),
        ("seed.txt", "1"),
        ("src/main.rs", program),
    ] {
        fs::write(root.join(file), text).unwrap();
    }
}

/// The summary of `sr build` in the workspace `root` with the store of `scratch`, and what its program prints then.
fn word_build(scratch: &Scratch, root: &Path) -> (String, String) {
    let built = scratch.command(&["build"]).current_dir(root).output().unwrap();
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert_eq!(built.status.code(), Some(0), "{stderr}");
    (summary(&built), word_printed(root))
}

/// The summary of a build of three actions that runs `compiled` of them.
fn finished(compiled: usize) -> String {
    format!("profile=dev · {compiled} compiled, {} reused\n", 3 - compiled)
}

/// What the program of the workspace `root` prints, or what it says when it fails.
fn word_printed(root: &Path) -> String {
    let app = format!("target/debug/app{}", std::env::consts::EXE_SUFFIX);
    let ran = Command::new(root.join(app)).output().unwrap();
    String::from_utf8_lossy(if ran.status.success() { &ran.stdout } else { &ran.stderr }).into_owned()
}

/// Contract: a result that names the run directory of a build script holds it. The key of a compile holds the tree of
/// the run, not its path, so a second workspace takes the compile of the first, whose program names the run directory
/// of the first. A sweep keeps that directory while a live workspace holds the result (disk spec D7). Catches a sweep
/// that removes the directory once its own workspace is gone, which breaks the program of the second workspace, where
/// the test holds the activity lock as a command that runs there. Oracle: the fixture, by
/// hand: the script writes `same`, and the three actions are the compile and the run of the build script, and the
/// compile of `app`. The run serves one workspace, so the second workspace runs it and takes both compiles.
#[test]
fn a_program_reads_the_run_directory_that_its_result_names_after_a_sweep() {
    let scratch = Scratch::new("run-directory");
    let [one, two] = ["one", "two"].map(|name| scratch.0.parent().unwrap().join(name));
    word_program(&one);
    word_program(&two);
    assert_eq!(word_build(&scratch, &one), (finished(3), "same".to_owned()));
    assert_eq!(word_build(&scratch, &two), (finished(1), "same".to_owned()));
    // A removal that fails leaves `one` a root, which can keep its run directory.
    subrosa::sys::fs::remove_protected(&one).unwrap();
    let _live = live(&scratch, &two);
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    assert_eq!(swept.status.code(), Some(0));
    assert_eq!(word_printed(&two), "same");
}

/// Contract: a run of a build script that gives its earlier output compiles nothing, and a take whose run directory
/// is gone refuses the result. A run with new inputs that seals the tree of an earlier run takes the directory of that
/// run (`Operation::first`), and the compile keeps its result, whose program names that directory. When the directory
/// is gone, the result of the run and the result of the compile both name it. So the script runs again, the compile
/// runs again, and its program names the new directory. Catches a compile that runs again after each run of its build
/// script, and a build that takes again a result whose program reads a file that is gone. Oracle: the fixture, by
/// hand: a change of `seed.txt` runs the script again, which writes `same` again, so one of the three actions runs.
/// Then the run and the compile of `app` run.
#[test]
fn a_take_refuses_a_result_whose_run_directory_is_gone() {
    let scratch = Scratch::new("run-again");
    let root = scratch.0.parent().unwrap().join("one");
    word_program(&root);
    assert_eq!(word_build(&scratch, &root), (finished(3), "same".to_owned()));
    let run = |dir: &PathBuf| dir.join("debug/build").is_dir();
    let earlier = scratch.outputs().into_iter().find(run).unwrap();
    fs::write(root.join("seed.txt"), "2").unwrap();
    assert_eq!(word_build(&scratch, &root), (finished(1), "same".to_owned()));
    subrosa::sys::fs::remove_protected(&earlier).unwrap();
    assert_eq!(word_build(&scratch, &root), (finished(2), "same".to_owned()));
}

/// Contract: after each build, a program finds each artifact file that it names (`CARGO_BIN_FILE_<DEP>`), also when the
/// stored file, or its directory, went since the last build. The second run of a producer gives equal bytes in another
/// directory than the first, and a key holds no path, so each result that can name the first directory must go too.
/// Catches a build that succeeds with a program that names a file that is gone, for a path from the entry of its
/// package and for one from its build script. Catches also a compile of the build script that gets the variable: Cargo
/// gives it to the run alone. Oracle: the fixture, by hand: the program runs both files, and four of the five actions
/// make a file or can name one. They are `guest` for the target and for the host, the run of the build script, and the
/// compile of `app`. The next build finds each file.
#[test]
fn a_build_makes_a_missing_artifact_file_again_and_each_result_that_names_it() {
    let guest = format!("guest{}", std::env::consts::EXE_SUFFIX);
    let entry = "guest = { artifact = \"bin\" }";
    let app = format!("[package]\nname = \"app\"\n\n[deps]\n{entry}\n\n[build-deps]\n{entry}\n");
    let script = "fn main() {\n    let file = std::env::var(\"CARGO_BIN_FILE_GUEST\").unwrap();\n    \
                  println!(\"cargo::rustc-env=FROM_SCRIPT={file}\");\n}\n";
    let program = "fn main() {\n    for file in [env!(\"CARGO_BIN_FILE_GUEST\"), env!(\"FROM_SCRIPT\")] {\n        \
                   assert!(std::process::Command::new(file).status().unwrap().success());\n    }\n}\n";
    for whole in [false, true] {
        let scratch = Scratch::new(if whole { "directory-again" } else { "file-again" });
        scratch.root(&["guest", "app"], "");
        scratch.write("guest/subrosa.toml", "[package]\nname = \"guest\"\n");
        scratch.write("guest/src/main.rs", "fn main() {\n    print!(\"same \");\n}\n");
        scratch.write("app/subrosa.toml", &app);
        scratch.write("app/build.rs", script);
        scratch.write("app/src/main.rs", program);
        let build = |compiled: usize| {
            let expected = format!("profile=dev · {compiled} compiled, {} reused\n", 5 - compiled);
            assert_eq!(word_build(&scratch, &scratch.0), (expected, "same same ".to_owned()));
        };
        build(5);
        for dir in scratch.outputs().into_iter().filter(|dir| dir.join(&guest).is_file()) {
            subrosa::sys::fs::remove_protected(&if whole { dir } else { dir.join(&guest) }).unwrap();
        }
        build(4);
        build(0);
    }
}

/// Contract: after an edit of a program that a package takes as a file, a build compiles only the crates whose compile read
/// it: `embeds` holds its bytes, `names` its path, and a macro gave `asks` its size and `lists` its path. The library and
/// `apart` read nothing. The first text brings each result back. A second worktree compiles only `lists`, whose macro
/// takes its whole environment, with the path of the worktree. Catches a compile of each crate of the package, and the
/// worse defect, a crate that holds the size or the path of an old program. Catches also a compile in each worktree for a
/// macro that reads one variable with no such path: `asks` here, and each program with `clap`, which reads the name of the
/// package. Oracle: the reads of the fixture, by hand, and the text and the size of the program.
#[test]
fn an_edit_of_a_taken_program_compiles_only_the_crates_that_read_it() {
    let scratch = Scratch::new("taken-readers");
    let macros = "use proc_macro::TokenStream;\n\n#[proc_macro]\npub fn size(_: TokenStream) -> TokenStream {\n    \
                  let guest = std::env::var(\"CARGO_BIN_FILE_GUEST\").unwrap();\n    \
                  std::fs::metadata(guest).unwrap().len().to_string().parse().unwrap()\n}\n\n\
                  #[proc_macro]\npub fn path(_: TokenStream) -> TokenStream {\n    \
                  let guest = std::env::vars().find(|(name, _)| name == \"CARGO_BIN_FILE_GUEST\").unwrap().1;\n    \
                  format!(\"{guest:?}\").parse().unwrap()\n}\n";
    let program = |body: &str| format!("fn main() {{\n    {body}\n}}\n");
    let starts = |path: &str| program(&format!("std::process::Command::new({path}).status().unwrap();"));
    let readers = [
        ("apart", program("")),
        ("asks", program("print!(\"{}\", macros::size!());")),
        (
            "embeds",
            program("print!(\"{}\", include_bytes!(env!(\"CARGO_BIN_FILE_GUEST\")).len());"),
        ),
        ("lists", starts("macros::path!()")),
        ("names", starts("env!(\"CARGO_BIN_FILE_GUEST\")")),
    ];
    let entry = "[package]\nname = \"app\"\n\n[deps]\nguest = { artifact = \"bin\" }\nmacros = true\n";
    for dir in ["one", "two"] {
        let write = |path: &str, text: &str| scratch.write(&format!("{dir}/{path}"), text);
        write("subrosa.toml", &super::manifest(&["guest", "macros", "app"], ""));
        write("guest/subrosa.toml", "[package]\nname = \"guest\"\n");
        write(
            "guest/src/main.rs",
            &program("print!(\"{}\", include_str!(\"../text\"));"),
        );
        write(
            "macros/subrosa.toml",
            "[package]\nname = \"macros\"\n\n[crates.macros]\nkind = \"proc-macro\"\n",
        );
        write("macros/src/lib.rs", macros);
        write("app/subrosa.toml", entry);
        write("app/src/lib.rs", "pub fn nothing() {}\n");
        for (name, text) in &readers {
            write(&format!("app/src/bin/{name}.rs"), text);
        }
    }
    let build = |dir: &str, text: &str, compiled: usize| {
        scratch.write(&format!("{dir}/guest/text"), text);
        let root = scratch.0.join(dir);
        let built = scratch.command(&["build"]).current_dir(&root).output().unwrap();
        let expected = format!("profile=dev · {compiled} compiled, {} reused\n", 8 - compiled);
        assert_eq!(summary(&built), expected, "{}", String::from_utf8_lossy(&built.stderr));
        let file = |name: &str| root.join(format!("target/debug/{name}{}", std::env::consts::EXE_SUFFIX));
        let size = fs::metadata(file("guest")).unwrap().len().to_string();
        let printed = readers
            .each_ref()
            .map(|(name, _)| Command::new(file(name)).output().unwrap().stdout);
        assert!(
            printed == ["", &size, &size, text, text].map(str::as_bytes),
            "{dir}: {size}"
        );
    };
    let long = "long".repeat(50_000);
    build("one", "short", 8);
    build("one", &long, 5);
    build("one", "short", 0);
    build("two", "short", 1);
}

/// Contract: a build script can write sources of its package, as code generators do: one file, or a new directory that it
/// moves into the place of the last one. After an edit of the input of the script, one build prints the new text, also
/// when the edit restores an earlier text or the source is gone. The source is an hour old before the edit, so a build
/// trusts the stat that it takes at its start. Catches a stat that is older than the write of the script, also of a
/// source that a `#[path]` names through `..`, and a saved run of the script that leaves the source of a later run in
/// place: the compile then keeps the old text. Catches SR5032 for a file that went with the last directory, where the
/// script declares `src`. Catches also a run that its own write makes stale, or that `remove_dir_all` leaves with no
/// result on Windows: each build then runs it again. The first happens when the script declares `.` and the engine
/// reads the source at a second path, `<root>/./src/word.rs`.
/// Oracle: the word of the edit, and no action after no edit. A run that adds a file to a directory that it declares
/// runs one more time, because its input changed.
#[test]
fn a_source_that_a_build_script_writes_reaches_the_compile_of_its_package() {
    let manifest = format!(
        "[package]\nname = \"app\"\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    let file = "fs::write(\"src/word.rs\", text).unwrap();";
    // The nested file has the word as its name.
    let directory = "let word = text.split('\"').nth(1).unwrap();\n    \
                     fs::create_dir_all(\"src/next/deep\").unwrap();\n    \
                     fs::write(\"src/next/mod.rs\", \"mod deep;\\npub use deep::WORD;\\n\").unwrap();\n    \
                     let deep = [\"mod \", word, \";\\npub use \", word, \"::WORD;\\n\"].concat();\n    \
                     fs::write(\"src/next/deep/mod.rs\", deep).unwrap();\n    \
                     fs::write([\"src/next/deep/\", word, \".rs\"].concat(), &text).unwrap();\n    \
                     let _ = fs::rename(\"src/word\", \"src/last\");\n    \
                     fs::rename(\"src/next\", \"src/word\").unwrap();\n    \
                     let _ = fs::remove_dir_all(\"src/last\");";
    // The last value counts the edits whose run adds a file to a directory that it declares.
    for (name, declared, write, path, adds) in [
        ("script-source", "word.txt", file, "", 0),
        ("script-path", "word.txt", file, "#[path = \"../src/word.rs\"]\n", 0),
        ("script-directory", "word.txt", directory, "", 0),
        ("script-declared", "src", directory, "", 3),
        ("script-root", ".", file, "", 1),
    ] {
        // The store is not in the workspace, because the tree of `.` holds each entry of the root.
        let scratch = Scratch::new(name);
        let root = scratch.0.parent().unwrap().join("root");
        scratch.write("../root/subrosa.toml", &manifest);
        let script = format!(
            "use std::fs;\n\nfn main() {{\n    println!(\"cargo::rerun-if-changed=word.txt\");\n    \
             println!(\"cargo::rerun-if-changed={declared}\");\n    \
             let text = fs::read_to_string(\"word.txt\").unwrap();\n    {write}\n}}\n"
        );
        scratch.write("../root/build.rs", &script);
        let program = "mod word;\n\nfn main() {\n    print!(\"{}\", word::WORD);\n}\n";
        scratch.write("../root/src/main.rs", &[path, program].concat());
        for (edit, word) in ["one", "two", "one"].into_iter().enumerate() {
            scratch.write("../root/word.txt", &format!("pub const WORD: &str = \"{word}\";\n"));
            assert_eq!(word_build(&scratch, &root).1, word, "{name}");
            age(&root.join("src"));
            if edit < adds {
                assert_eq!(word_build(&scratch, &root).1, word, "{name}");
            }
            assert_eq!(word_build(&scratch, &root), (finished(0), word.to_owned()), "{name}");
        }
        let source = root.join("src/word");
        fs::remove_file(source.with_extension("rs"))
            .or_else(|_| fs::remove_dir_all(source))
            .unwrap();
        assert_eq!(word_build(&scratch, &root).1, "one", "{name}");
    }
}

/// Contract: a build takes a saved run of a build script only while the checkout holds what that run left. So `made`
/// holds the files of the input, also after a switch to another input and back. Catches a file of the other input that
/// stays where the script removes it, replaces its directory, or empties that directory. Each reader of the directory
/// then gets a file too many. The first run finds a clean checkout, so it removes nothing. Catches also a run that its
/// own write makes stale.
/// Oracle: the names in the input, by hand, as `cargo build` leaves them, and no action after no edit. A script that
/// lists a directory and then changes it runs one more time, because its listing changed.
#[test]
fn a_saved_run_of_a_build_script_leaves_no_file_of_another_run() {
    let manifest = format!(
        "[package]\nname = \"app\"\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    for (name, clears) in [
        (
            "removes",
            "let _ = fs::create_dir(\"made\");\n    let _ = fs::remove_file(\"made/two\");",
        ),
        (
            "again",
            "let _ = fs::remove_dir_all(\"made\");\n    fs::create_dir(\"made\").unwrap();",
        ),
        (
            "moves",
            "let _ = fs::rename(\"made\", \"last\");\n    fs::create_dir(\"made\").unwrap();\n    \
             let _ = fs::remove_dir_all(\"last\");",
        ),
        (
            "empties",
            "fs::create_dir_all(\"made\").unwrap();\n    for entry in fs::read_dir(\"made\").unwrap() {\n        \
             fs::remove_file(entry.unwrap().path()).unwrap();\n    }",
        ),
    ] {
        let scratch = Scratch::new(name);
        scratch.write("subrosa.toml", &manifest);
        let script = format!(
            "use std::fs;\n\nfn main() {{\n    println!(\"cargo::rerun-if-changed=names.txt\");\n    {clears}\n    \
             for name in fs::read_to_string(\"names.txt\").unwrap().split(' ') {{\n        \
             fs::write([\"made/\", name].concat(), name).unwrap();\n    }}\n}}\n"
        );
        scratch.write("build.rs", &script);
        scratch.write("src/main.rs", "fn main() {}\n");
        for names in ["one", "one two", "one", "one two", "one"] {
            scratch.write("names.txt", names);
            word_build(&scratch, &scratch.0);
            let made = fs::read_dir(scratch.0.join("made")).unwrap();
            let mut made: Vec<_> = (made.map(|entry| entry.unwrap().file_name().into_string().unwrap())).collect();
            made.sort();
            assert_eq!(made.join(" "), names, "{name}");
            if name == "empties" {
                word_build(&scratch, &scratch.0);
            }
            assert_eq!(word_build(&scratch, &scratch.0).0, finished(0), "{name}: {names}");
        }
    }
}

/// Contract: the target of a link is an input of its own, and no part of the listing that holds the link. So the first
/// build of a clean checkout passes when a build script makes the target. A target that comes later reaches the next
/// build, as after `git submodule update`. Catches a listing that gives a link the kind of its target: a fresh listing
/// then changes while the build runs (SR5032), and the stamp of an old one hides the target from each later build.
/// Oracle: the count of tests, by hand: one in the library, then one more behind the link `tests`.
#[cfg(unix)]
#[test]
fn the_target_of_a_link_is_an_input_of_its_own() {
    use std::os::unix::fs::symlink;

    let scratch = Scratch::new("links");
    let manifest = format!(
        "[package]\nname = \"app\"\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &manifest);
    scratch.write(
        "build.rs",
        "use std::fs;\n\nfn main() {\n    fs::create_dir_all(\"made\").unwrap();\n    \
         fs::write(\"made/word\", \"one\").unwrap();\n}\n",
    );
    scratch.write(
        "src/lib.rs",
        "#[test]\nfn it_reads() {\n    assert_eq!(include_str!(\"linked/word\"), \"one\");\n}\n",
    );
    scratch.write("data/notes", "");
    symlink("../made", scratch.0.join("src/linked")).unwrap();
    symlink("data/tests", scratch.0.join("tests")).unwrap();
    let passed = |tests: &str| {
        let output = scratch.sr(&["test"]);
        assert_eq!(output.status.code(), Some(0));
        assert!(summary(&output).contains(tests), "{tests}");
    };
    passed("1 test passed");
    // The root is an hour old, so its stamp counts. The target changes no entry of the root.
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    fs::File::open(&*scratch.0).unwrap().set_modified(old).unwrap();
    passed("1 test passed");
    scratch.write("data/tests/main.rs", "#[test]\nfn it_runs() {}\n");
    passed("2 tests passed");
}

/// Contract: a path dependency outside the root of the workspace builds as a member does. A build has one state of each
/// file, also when two tools name it by two paths. Here rustc and the script name a source by its absolute path, and a
/// trace names it from the root. So one build prints the text of the last edit, and a build after no edit runs nothing.
/// Catches SR5012 for a source that nobody changed: its compile then runs again. Catches also a build that passes with
/// the old program, because the compile takes the digest from before the script wrote the source. From the first `three`
/// on, no checkout holds the package, as for a path dependency into another repository, and the script declares only the
/// text that it reads. Catches then a build that returns to `three` and keeps the source of `four`, because the saved
/// run does not name the source that it left.
/// Oracle: the word of the edit, by hand. The five actions are `mac`, the build script, its run, `outer`, and `app`.
#[test]
fn a_package_outside_the_root_builds_as_a_member_does() {
    let scratch = Scratch::new("outside-root");
    let package = |name: &str, more: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n{more}")
    };
    let app = "[package]\nname = \"app\"\n\n[deps]\nouter = { path = \"../outer\" }\n\n[toolchain]\nchannel = ";
    scratch.write("subrosa.toml", &format!("{app}\"{}\"\n", pinned::channel()));
    scratch.write("src/main.rs", "fn main() {\n    print!(\"{}\", outer::WORD);\n}\n");
    // The directory above the root is the top of a checkout, so a trace names each file there from the root.
    fs::create_dir(scratch.0.join("../.git")).unwrap();
    scratch.write("../mac/Cargo.toml", &package("mac", "[lib]\nproc-macro = true\n"));
    scratch.write(
        "../mac/src/lib.rs",
        "use proc_macro::TokenStream;\n\n#[proc_macro]\npub fn word(_: TokenStream) -> TokenStream {\n    \
         \"word::WORD\".parse().unwrap()\n}\n",
    );
    scratch.write(
        "../outer/Cargo.toml",
        &package("outer", "[dependencies]\nmac = { path = \"../mac\" }\n"),
    );
    let script = r#"use std::{env, fs, path::Path};

fn main() {
    let word = Path::new(&env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("src/word.rs");
    println!("cargo::rerun-if-changed=word.txt");
    println!("cargo::rerun-if-changed={}", word.display());
    fs::write(word, fs::read("word.txt").unwrap()).unwrap();
}
"#;
    scratch.write("../outer/build.rs", script);
    scratch.write(
        "../outer/src/lib.rs",
        "mod word;\n\npub const WORD: &str = mac::word!();\n",
    );
    let unchanged = "profile=dev · 0 compiled, 5 reused\n";
    for word in ["one", "two", "three", "four", "three"] {
        // A trace names each file outside a checkout by its absolute path.
        if word == "three" && fs::remove_dir(scratch.0.join("../.git")).is_ok() {
            let declared = "    println!(\"cargo::rerun-if-changed={}\", word.display());\n";
            scratch.write("../outer/build.rs", &script.replace(declared, ""));
        }
        scratch.write("../outer/word.txt", &format!("pub const WORD: &str = \"{word}\";\n"));
        assert_eq!(word_build(&scratch, &scratch.0).1, word);
        assert_eq!(
            word_build(&scratch, &scratch.0),
            (unchanged.to_owned(), word.to_owned())
        );
    }
}

/// Contract: a build compiles the text that a build script wrote. This also holds when the script writes at the real
/// path of the file, and the crate names the file in another way. In the first row, the crate and the script name it
/// through `..`. In the second row, the directory of the member is a link that leads out of the workspace. In the third
/// row, the file is behind a link in the package, and nothing holds it before the first build. Catches a build that
/// passes with the old program, because the compile takes the digest from before the script wrote the file.
/// Catches SR5032, which stops the build because of the write of its own script. Catches also SR5012 for that write:
/// the next build then runs the script again.
/// Oracle: the word of the edit, by hand. The four actions are the build script, its run, `util`, and `app`.
#[cfg(unix)]
#[test]
fn a_source_that_a_build_script_writes_at_its_real_path_reaches_its_package() {
    let script = r#"use std::{env, fs, path::Path};

fn main() {
    let text = Path::new(&env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("NAME.txt");
    println!("cargo::rerun-if-changed={}", text.display());
    println!("cargo::rerun-if-changed={}", text.with_extension("rs").display());
    let real = fs::canonicalize(&text).unwrap();
    fs::write(real.with_extension("rs"), fs::read(text).unwrap()).unwrap();
}
"#;
    for (name, link, file) in [
        ("real-parent", "", "../shared/word"),
        ("real-member", "util", "src/word"),
        ("real-directory", "util/src/shared", "src/shared/word"),
    ] {
        let scratch = Scratch::new(name);
        if !link.is_empty() {
            let (link, real) = (scratch.0.join(link), scratch.0.parent().unwrap().join("real"));
            fs::rename(&link, &real).or_else(|_| fs::create_dir(&real)).unwrap();
            std::os::unix::fs::symlink(real, link).unwrap();
        }
        scratch.write("util/build.rs", &script.replace("NAME", file));
        let include = format!("include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/{file}.rs\"))");
        let library = format!("pub fn greet() -> &'static str {{\n    {include}\n}}\n");
        scratch.write("util/src/lib.rs", &library);
        // What the program prints after each edit, and the summary of the build after it. A failure shows both words.
        let built = ["one", "two"].map(|word| {
            scratch.write(&format!("util/{file}.txt"), &format!("\"{word}\"\n"));
            let printed = word_build(&scratch, &scratch.0).1;
            (printed, word_build(&scratch, &scratch.0).0)
        });
        let unchanged = "profile=dev · 0 compiled, 4 reused\n";
        assert_eq!(
            built,
            ["one\n", "two\n"].map(|word| (word.into(), unchanged.into())),
            "{name}"
        );
    }
}

/// Contract: each action after a build script sees what the script left in the project: the text of a file, and the
/// entries of a directory. A program that the script starts can write them too. On macOS no tracer enters `/bin/sh`, so
/// no trace shows its writes. Catches a build that passes with the old text or the old entries, because it read them
/// before the script ran. Catches also SR5032, which blames another program for a path that the script looked at before
/// such a write, as for `git submodule` in the script of `libgit2-sys` (2026-12-27).
/// Oracle: one line and one entry for each turn, by hand, as `cargo build` gives them.
#[cfg(unix)]
#[test]
fn what_a_build_script_leaves_in_the_project_reaches_each_later_action() {
    let itself = r#"fs::write("text", fs::read_to_string("text").unwrap_or_default() + "line\n").unwrap();
    fs::create_dir_all("made").unwrap();
    fs::write(std::path::Path::new("made").join(turn), "").unwrap();"#;
    let shell = r#"let line = "echo line >> text && mkdir -p made && touch made/$0";
    assert!(std::process::Command::new("/bin/sh").args(["-c", line, &turn]).status().unwrap().success());"#;
    let look = r#"let _ = (fs::exists("made"), fs::read_dir("made").map(Iterator::count), fs::read("text"));"#;
    for (name, writes) in [
        ("leaves-itself", itself),
        ("leaves-shell", shell),
        ("leaves-look", &format!("{look}\n    {shell}")),
    ] {
        let scratch = Scratch::new(name);
        let script = r#"use std::fs;

fn main() {
    println!("cargo::rerun-if-changed=turn");
    let turn = fs::read_to_string("turn").unwrap();
    WRITES
}
"#;
        scratch.write("util/build.rs", &script.replace("WRITES", writes));
        scratch.write(
            "app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\nutil = true\n\n[build-deps]\nutil = true\n",
        );
        scratch.write(
            "app/build.rs",
            r#"fn main() {
    let made = std::fs::read_dir("../util/made").unwrap().count();
    println!("cargo::rustc-env=MADE={made}");
}
"#,
        );
        scratch.write(
            "app/src/main.rs",
            r#"fn main() {
    print!("{} {}", include_str!("../../util/text").lines().count(), env!("MADE"));
}
"#,
        );
        for turn in 1..=3 {
            scratch.write("util/turn", &turn.to_string());
            assert_eq!(word_build(&scratch, &scratch.0).1, format!("{turn} {turn}"), "{name}");
        }
    }
}

/// Contract: a build that ends with success keeps no old text. A build script can write a source of another package while
/// rustc compiles that package. The build then names the source (SR5012), and the next build compiles its new text.
/// Catches a compile that keys the text after the script but holds the text from before it: each later build then keeps
/// the old program. The script names the source as rustc does, with no `..`. Oracle: the word of the edit, by hand. The
/// marks give the order: rustc of `app` reads the source, the script writes it, and rustc of `maker`, which waits for
/// that script, lets rustc of `app` end. The first build has no such marks, because they can outlive it for a moment.
/// The compile of `app` and the script need two CPU slots at one time. Its own machine keeps both slots available.
#[test]
fn own_machine_a_source_that_a_script_writes_during_its_compile_compiles_again() {
    let app = "mod word;\n\nfn main() {\n    print!(\"{}\", word::WORD);\n}\n";
    let maker = "pub const WORD: &str = env!(\"WORD\");\nm::mark!(\"written\");\n";
    let members = [("app", "m = true\n", app), ("maker", "m = true\n", maker)];
    let scratch = super::doc::gated("written-source", &members);
    let script = r#"use std::{env, fs, path::Path, thread, time::Duration};

fn main() {
    println!("cargo::rerun-if-changed=word.txt");
    let word = fs::read_to_string("word.txt").unwrap();
    println!("cargo::rustc-env=WORD={word}");
    let root = Path::new(&env::var_os("CARGO_MANIFEST_DIR").unwrap()).with_file_name("");
    let read = || {
        let mut operations = fs::read_dir(root.join("store/tmp")).unwrap().flatten();
        operations.any(|operation| operation.path().join("tmp/read").exists())
    };
    let end = std::time::Instant::now() + Duration::from_secs(60);
    while word == "two" && !read() {
        assert!(std::time::Instant::now() < end, "the compile of `app` does not run at once");
        thread::sleep(Duration::from_millis(10));
    }
    fs::write(root.join("app/src/word.rs"), format!("pub const WORD: &str = {word:?};\n")).unwrap();
}
"#;
    scratch.write("maker/build.rs", script);
    scratch.write("app/src/word.rs", "pub const WORD: &str = \"one\";\n");
    let build = |word: &str, marks: &str| {
        scratch.write("maker/word.txt", word);
        scratch.write("app/src/main.rs", &format!("{app}{marks}"));
        let built = scratch.sr(&["build", "--set", "jobs=2"]);
        assert_eq!(built.status.code(), Some(0));
        String::from_utf8(built.stderr).unwrap()
    };
    build("one", "");
    let changed = "warning[SR5012]: `app/src/word.rs` changed while the compile of `app` ran";
    let stderr = build("two", "m::mark!(\"read\");\nm::wait!(\"written\");\n");
    assert!(stderr.contains(changed), "{stderr}");
    // The next build does not compile `maker`, which opens the gate of `app`.
    scratch.write("store/gate/written", "");
    assert_eq!(word_build(&scratch, &scratch.0).1, "two");
}

/// Contract: a saved result holds the text that its key names. Another program can write a source while rustc compiles
/// it, and then restore the first text, as `git stash` and `git stash pop` do in a second terminal. The build then
/// stops (SR5032), and the next build compiles the first text. Catches a compile whose key holds the first text, which
/// the file holds before and after it, and whose program holds the second one: each later build then keeps it.
/// Oracle: the word in the file, by hand. rustc reads the source between the two marks. The first build has no marks,
/// because they can outlive it for a moment.
#[test]
fn a_source_that_another_program_swaps_during_its_compile_compiles_again() {
    let app = "include!(\"word.rs\");\n\nfn main() {\n    print!(\"{WORD}\");\n}\n";
    let scratch = super::doc::gated("swapped-source", &[("app", "m = true\n", app)]);
    let source = |word: &str| scratch.write("app/src/word.rs", &format!("const WORD: &str = \"{word}\";\n"));
    let gate = |mark: &str, open: &str| format!("m::mark!({mark:?});\nm::wait!({open:?});\n");
    source("one");
    assert_eq!(word_build(&scratch, &scratch.0).1, "one");
    let gated = [&gate("started", "swapped"), app, &gate("read", "restored")].concat();
    scratch.write("app/src/main.rs", &gated);
    let log = scratch.0.with_extension("log");
    let mut child = super::doc::doc_child(&scratch, &["build"], &log);
    for (mark, word, open) in [("started", "two", "swapped"), ("read", "one", "restored")] {
        super::doc::await_mark(&scratch, mark, &mut child, &log);
        source(word);
        scratch.write(&format!("store/gate/{open}"), "");
    }
    let status = child.wait().unwrap();
    let stderr = fs::read_to_string(&log).unwrap();
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[SR5032]: `app/src/word.rs` changed while subrosa used it"),
        "{stderr}"
    );
    assert_eq!(word_build(&scratch, &scratch.0).1, "one");
}

/// Contract: two worktrees that share a store each get their own observable package paths. A proc macro is code of
/// the project in the compiler. It takes the path of its worktree with no file lookup: from a variable by its name,
/// from its whole environment, or from its working directory. Its product holds whether a directory of that path has
/// the name `from`. The two workspaces hold identical sources, so the check passes in `from` and must stop with E0080
/// in `to`. Catches a second workspace that takes the product of the first. Oracle: the directory names, by hand.
#[test]
fn a_macro_that_takes_its_workspace_from_its_process_expands_in_each_workspace() {
    let named = "std::env::var_os(\"CARGO_MANIFEST_DIR\").unwrap()";
    let listed = "std::env::vars_os().find(|(name, _)| name == \"CARGO_MANIFEST_DIR\").unwrap().1";
    let working = "std::env::current_dir().unwrap()";
    let root = format!(
        "[workspace]\nmembers = [\"derive\", \"user\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    let mut answers = Vec::new();
    for (name, dir) in [
        ("macro-named", named),
        ("macro-listed", listed),
        ("macro-working", working),
    ] {
        let scratch = Scratch::new(name);
        let base = scratch.0.parent().unwrap();
        let derive = format!(
            "#[proc_macro]\npub fn origin(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{\n    \
             let dir = {dir};\n    \
             let producer = std::path::Path::new(&dir).components().any(|part| part.as_os_str() == \"from\");\n    \
             format!(\"const _: () = assert!({{producer}});\").parse().unwrap()\n}}\n"
        );
        for workspace in ["from", "to"] {
            let workspace = base.join(workspace);
            for (file, text) in [
                ("subrosa.toml", root.as_str()),
                (
                    "derive/subrosa.toml",
                    "[package]\nname = \"derive\"\n\n[crates.derive]\nkind = \"proc-macro\"\n",
                ),
                ("derive/src/lib.rs", derive.as_str()),
                (
                    "user/subrosa.toml",
                    "[package]\nname = \"user\"\n\n[deps]\nderive = true\n",
                ),
                ("user/src/lib.rs", "derive::origin!();\n"),
            ] {
                let file = file.split('/').fold(workspace.clone(), |path, part| path.join(part));
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
            let answer = scratch
                .command(&["check", "-p", "user"])
                .current_dir(workspace)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&answer.stderr);
            answers.push((name, answer.status.code(), stderr.contains("E0080")));
        }
    }
    let expected = [
        ("macro-named", Some(0), false),
        ("macro-named", Some(1), true),
        ("macro-listed", Some(0), false),
        ("macro-listed", Some(1), true),
        ("macro-working", Some(0), false),
        ("macro-working", Some(1), true),
    ];
    assert_eq!(answers, expected);
}

/// Contract: a second worktree takes the program of the first one, also when a build script gives the linker the absolute
/// name of a file of its worktree, as that of ripgrep does on Windows. The invocation holds the root as a symbol, so
/// each worktree reads its own file, and a change of that file links again. The program also uses a macro of a library
/// that holds a format string, and rustc reads the source of the library again to find the string. Catches a program that
/// serves one worktree alone, because a proc macro is in its closure and its dep-info names neither file. Oracle: five
/// actions by hand, the proc macro, the library, the build script, its run and the program. Only the run gets a path of
/// its worktree.
#[test]
fn a_second_worktree_takes_a_program_whose_compile_reads_a_file_with_no_dep_info() {
    let scratch = Scratch::new("linker-file");
    // Each worktree is a root of its own beside the store.
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let root = format!(
        "[workspace]\nmembers = [\"app\", \"mac\", \"rules\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    let builds = |worktree: &str, counts: &str| {
        let mut build = scratch.command(&["build", "-p", "app"]);
        let built = build.current_dir(scratch.0.join(worktree)).output().unwrap();
        assert_eq!(
            (built.status.code(), summary(&built)),
            (Some(0), format!("profile=dev · {counts}\n")),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
    };
    for (worktree, counts) in [("one", "5 compiled, 0 reused"), ("two", "1 compiled, 4 reused")] {
        for (file, text) in [
            ("subrosa.toml", root.as_str()),
            ("rules/subrosa.toml", "[package]\nname = \"rules\"\n"),
            (
                "rules/src/lib.rs",
                "#[macro_export]\nmacro_rules! some {\n    ($value:expr) => {\n        match $value {\n            \
                 Some(value) => value,\n            None => panic!(\"none\"),\n        }\n    };\n}\n",
            ),
            (
                "mac/subrosa.toml",
                "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
            ),
            (
                "mac/src/lib.rs",
                "#[proc_macro]\npub fn one(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
                 \"1\".parse().unwrap()\n}\n",
            ),
            (
                "app/subrosa.toml",
                "[package]\nname = \"app\"\n\n[deps]\nmac = true\nrules = true\n",
            ),
            // Each driver of a linker reads more arguments from the file after `@`.
            (
                "app/build.rs",
                "fn main() {\n    let dir = std::env::current_dir().unwrap();\n    \
                 println!(\"cargo::rustc-link-arg-bins=@{}\", dir.join(\"link.txt\").display());\n}\n",
            ),
            ("app/link.txt", "\n"),
            (
                "app/src/main.rs",
                "fn main() {\n    println!(\"{}\", rules::some!(Some(mac::one!())));\n}\n",
            ),
        ] {
            scratch.write(&format!("{worktree}/{file}"), text);
        }
        builds(worktree, counts);
    }
    scratch.write("two/app/link.txt", "\n\n");
    builds("two", "1 compiled, 4 reused");
}

/// Contract: on Windows, a second worktree takes each crate that uses a macro library with the static C runtime, as with
/// the shared one. The start of that runtime copies the environment, which holds paths of the worktree, so the library
/// links with no copy when none of its code reads one. A macro with C code that reads the copy keeps it, and each crate
/// that uses it serves one worktree. The flags are those of ripgrep. Catches a crate that compiles again in each
/// worktree, and a macro that loses its environment. Oracle: two compiles by hand, the macro and the crate that uses it,
/// and `PATH`, which each process has.
#[cfg(windows)]
#[test]
fn a_second_worktree_takes_a_crate_whose_macro_has_the_static_c_runtime() {
    let scratch = Scratch::new("static-crt");
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let flags = "\n[target.\"cfg(all())\"]\nrustflags = [\"-Ctarget-feature=+crt-static\", \
                 \"-Clink-args=/DELAYLOAD:userenv.dll delayimp.lib\"]\n";
    let reads = "unsafe { getenv(b\"PATH\\0\".as_ptr()).is_null() }";
    for (name, missing, second) in [
        ("quiet", "false", "0 compiled, 2 reused"),
        ("reads", reads, "1 compiled, 1 reused"),
    ] {
        for (worktree, counts) in [("one", "2 compiled, 0 reused"), ("two", second)] {
            let root = format!("{name}/{worktree}");
            scratch.write(
                &format!("{root}/subrosa.toml"),
                &super::manifest(&["app", "mac"], flags),
            );
            scratch.write(
                &format!("{root}/mac/subrosa.toml"),
                "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
            );
            scratch.write(
                &format!("{root}/mac/src/lib.rs"),
                &format!(
                    "unsafe extern \"C\" {{\n    fn getenv(name: *const u8) -> *const u8;\n}}\n\n#[proc_macro]\n\
                     pub fn missing(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{\n    \
                     let missing: bool = {missing};\n    missing.to_string().parse().unwrap()\n}}\n"
                ),
            );
            scratch.write(
                &format!("{root}/app/subrosa.toml"),
                "[package]\nname = \"app\"\n\n[deps]\nmac = true\n",
            );
            scratch.write(
                &format!("{root}/app/src/main.rs"),
                "fn main() {\n    println!(\"{}\", mac::missing!());\n}\n",
            );
            let root = scratch.0.join(root);
            let built = scratch
                .command(&["build", "-p", "app"])
                .current_dir(&root)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&built.stderr);
            assert_eq!(
                (built.status.code(), summary(&built)),
                (Some(0), format!("profile=dev · {counts}\n")),
                "{name}: {stderr}"
            );
            let app = Command::new(root.join("target/debug/app.exe")).output().unwrap();
            assert_eq!(app.stdout, b"false\n", "{name}");
        }
    }
}

/// Contract: stores digest notes for build-read files at least 256 KiB,
/// with paths and stats. Probe notes hold program, arguments, program stat, and output. Cold builds in other
/// workspaces reuse stored digest or probe notes while stats match. Changed stats cause file reads or probe reruns.
/// Catches no note, a note that no build takes, and a note that a build takes for another stat, of each kind. Oracle:
/// the program of each worktree includes one fixture of 2.7 MB, which is older than the test, so its stat is not racy. A
/// note holds the path, the stat tuple (44 bytes), the BLAKE3 of the file, then the BLAKE3 of the rest. A false digest in
/// the note of the file compiles that program again, and not its library. A false digest under another stat changes
/// nothing, so a second worktree reuses each result. The commit in the output of `rustc -vV` is in the identity of the
/// compiler, so another one compiles each unit again. Its note holds program, NUL-delimited `-vV`, stat tuple, output, and
/// BLAKE3 of the remaining content.
#[test]
fn a_note_serves_each_workspace_of_the_store() {
    use subrosa::digest::B3;

    let scratch = Scratch::new("notes");
    // Windows stamps a write with the time of its last clock tick. A build that starts less than a tick after the write
    // of its sources cannot show that they did not change while it ran (SR5012). So each worktree is older than the
    // first build.
    let others = ["notes-two", "notes-three", "notes-four", "notes-five"].map(Scratch::new);
    let shared = crate::support::scratch::root().join("tests/fixtures/semver/reqs.jsonl");
    let program = format!(
        "const SHARED: &[u8] = include_bytes!({shared:?});\n\nfn main() {{\n    println!(\"{{}} {{}}\", util::greet(), SHARED.len());\n}}\n"
    );
    others
        .iter()
        .chain([&scratch])
        .for_each(|worktree| worktree.write("app/src/main.rs", &program));
    assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 2 compiled, 0 reused\n");
    let of_shared = |bytes: &[u8]| {
        let path = String::from_utf8_lossy(&bytes[..bytes.len().saturating_sub(108)]).into_owned();
        (Path::new(&path).file_name() == shared.file_name()).then_some(path)
    };
    let (note, bytes, path) = (fs::read_dir(scratch.0.join("store/digests-v1")).unwrap().flatten())
        .map(|entry| (entry.path(), fs::read(entry.path()).unwrap()))
        .find_map(|(note, bytes)| Some((note, bytes.clone(), of_shared(&bytes)?)))
        .unwrap();
    let digest = &bytes[bytes.len() - 64..bytes.len() - 32];
    assert_eq!(digest, B3::of(&fs::read(&path).unwrap()).as_bytes());
    // A note with a false digest under the stat of the file, then another under another size.
    let forge = |other_size: bool| {
        let mut body = bytes[..bytes.len() - 64].to_vec();
        if other_size {
            let size = body.len() - 44 + 16;
            body[size] ^= 1;
        }
        body.extend_from_slice(B3::of(if other_size { b"other" } else { b"false" }).as_bytes());
        let check = B3::of(&body);
        body.extend_from_slice(check.as_bytes());
        fs::write(&note, body).unwrap();
    };
    let worktree = |other: &Scratch| {
        let mut command = scratch.command(&["build"]);
        summary(&command.current_dir(&other.0).output().unwrap())
    };
    forge(false);
    assert_eq!(worktree(&others[0]), "profile=dev · 1 compiled, 1 reused\n");
    forge(true);
    assert_eq!(worktree(&others[1]), "profile=dev · 0 compiled, 2 reused\n");

    let args = b"\0-vV\0";
    let (note, bytes, tuple) = (fs::read_dir(scratch.0.join("store/probes-v1")).unwrap().flatten())
        .map(|entry| (entry.path(), fs::read(entry.path()).unwrap()))
        .find_map(|(note, bytes)| {
            let tuple = bytes.windows(args.len()).position(|window| window == args)? + args.len();
            Some((note, bytes, tuple))
        })
        .unwrap();
    // A note with another commit under the stat of rustc, then under another size.
    let commit = b"\ncommit-hash: ";
    let commit = bytes.windows(commit.len()).position(|window| window == commit).unwrap() + commit.len();
    let forge = |other_size: bool| {
        let mut body = bytes[..bytes.len() - 32].to_vec();
        if other_size {
            body[tuple + 16] ^= 1;
        }
        body[commit] = if body[commit] == b'0' { b'1' } else { b'0' };
        let check = B3::of(&body);
        body.extend_from_slice(check.as_bytes());
        fs::write(&note, body).unwrap();
    };
    forge(false);
    assert_eq!(worktree(&others[2]), "profile=dev · 2 compiled, 0 reused\n");
    forge(true);
    assert_eq!(worktree(&others[3]), "profile=dev · 0 compiled, 2 reused\n");
}

/// The build script of `mid`: it runs the binary of its artifact dependency `tool` through the names of Cargo.
const RUNS_TOOL: &str = r#"use std::{env, path::Path, process::Command};

fn main() {
    let file = env::var("CARGO_BIN_FILE_TOOL_tool").unwrap();
    assert_eq!(env::var("CARGO_BIN_FILE_TOOL").unwrap(), file);
    assert_eq!(option_env!("CARGO_BIN_FILE_TOOL"), None);
    assert_eq!(Path::new(&file).parent().unwrap(), Path::new(&env::var("CARGO_BIN_DIR_TOOL").unwrap()));
    let made = Command::new(&file).output().unwrap();
    println!("cargo::rustc-env=MADE={}", String::from_utf8(made.stdout).unwrap().trim());
}
"#;

/// Contract: a build for CI gives the same bytes of each final file in each store and in each root, on one host with
/// one toolchain (owner, 2026-12-02). rustc names each file of a store package `<name>-<version>/<path>`, as Cargo
/// `trim-paths` does. A build that builds once keeps its debug data in an ELF binary, and in a dSYM beside a Mac binary,
/// whose debug map rustc strips. On macOS, ld64 derives `LC_UUID` and the code signature from the store paths of that
/// debug map, so they differ ([`macho::without_identity`]), and the relocation map of the dSYM names the binary in the
/// store ([`bundle`]). Catches a path of the store in a final file: in the panic location of a dependency, in a split
/// debug file name of Linux, or in a member of a dSYM. Catches a dSYM with no debug data of a dependency. Oracle: the
/// bytes of the first build, the path of each store and each root, which no final file may hold, and the remapped
/// source of the dependency, which each dSYM names. One store is below its root, as a cache of GitLab CI needs, and the
/// program prints the name of a file that its build script wrote. Catches a name of that file which tells where the
/// store is. Windows is not checked.
#[cfg(not(windows))]
#[test]
fn a_build_for_ci_gives_equal_bytes_in_each_store() {
    let scratch = Scratch::new("ci-bytes");
    // Each project is a root of its own beside the stores.
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let real = fs::canonicalize(scratch.0.parent().unwrap()).unwrap();
    let pin = pinned::channel();
    scratch.write(
        "registry/le/af/leaf",
        &format!(
            "{{\"name\":\"leaf\",\"vers\":\"1.0.0\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\
             \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            "1".repeat(64)
        ),
    );
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    let index = format!("index={}", scratch.0.join("registry").display());
    let mut built = Vec::new();
    // The two stores and the two roots differ in length, so no equal-length path can hide in the bytes.
    for (store, root) in [("r/one/store-a", "one"), ("store-bb", "two-two")] {
        let tree = format!("../{store}/src-v1/leaf-1.0.0-{}", "1".repeat(32));
        scratch.write(
            &format!("{tree}/Cargo.toml"),
            "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
        );
        scratch.write(
            &format!("{tree}/src/lib.rs"),
            "pub fn half(value: u32) -> u32 {\n    assert!(value % 2 == 0, \"odd value\");\n    value / 2\n}\n",
        );
        scratch.write(
            &format!("{root}/subrosa.toml"),
            &format!("[package]\nname = \"app\"\n\n[deps]\nleaf = \"1\"\n\n[toolchain]\nchannel = \"{pin}\"\n"),
        );
        scratch.write(
            &format!("{root}/src/main.rs"),
            "include!(concat!(env!(\"OUT_DIR\"), \"/made.rs\"));\n\nfn main() {\n    println!(\"{} {MADE}\", leaf::half(4));\n}\n",
        );
        scratch.write(
            &format!("{root}/build.rs"),
            "fn main() {\n    let made = std::env::var(\"OUT_DIR\").unwrap() + \"/made.rs\";\n    \
             std::fs::write(made, \"const MADE: &str = file!();\").unwrap();\n}\n",
        );
        let store = format!("store={}", real.join(store).display());
        let mut build = scratch.command(&["--set", &store, "--set", &index, "build"]);
        let output = build
            .env("CI", "true")
            .current_dir(real.join("r").join(root))
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let debug = real.join("r").join(root).join("target/debug");
        let mut files = vec![("app".to_owned(), fs::read(debug.join("app")).unwrap())];
        if cfg!(target_os = "macos") {
            files.extend(bundle(&debug.join("app.dSYM")));
            let dwarf = &files
                .iter()
                .find(|(name, _)| name == "Contents/Resources/DWARF/app")
                .unwrap()
                .1;
            let source = b"leaf-1.0.0/src/lib.rs";
            assert!(
                dwarf.windows(source.len()).any(|window| window == source),
                "the dSYM has no debug data of leaf"
            );
        }
        built.push(files);
    }
    for path in ["store-bb", "r/one", "r/two-two"] {
        let path = real.join(path).display().to_string();
        for (name, bytes) in built.iter().flatten() {
            let held = bytes.windows(path.len()).any(|window| window == path.as_bytes());
            assert!(!held, "{name} holds {path}");
        }
    }
    for files in &mut built {
        for (_, bytes) in files.iter_mut() {
            *bytes = macho::without_identity(bytes);
        }
    }
    assert!(built[0] == built[1], "the two builds for CI give other bytes");
}

/// Each file of the bundle `dir`, by its path in the bundle, in order. dsymutil names the binary by its path in the
/// store in the relocation map of the bundle (owner, 2026-12-02), so the value of `binary-path` reads `<binary>`.
#[cfg(not(windows))]
fn bundle(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(next) = dirs.pop() {
        for entry in fs::read_dir(next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            let mut bytes = fs::read(&path).unwrap();
            if path.extension().is_some_and(|extension| extension == "yml") {
                let text = String::from_utf8(bytes).unwrap();
                let lines = (text.lines()).map(|line| {
                    if line.starts_with("binary-path:") {
                        "binary-path: <binary>"
                    } else {
                        line
                    }
                });
                bytes = lines.collect::<Vec<_>>().join("\n").into_bytes();
            }
            let name = path.strip_prefix(dir).unwrap().to_str().unwrap().to_owned();
            files.push((name, bytes));
        }
    }
    files.sort();
    files
}

/// Contract (Linux and macOS): a build script and a procedural macro walk a `HashMap` in one order, in each run and on
/// each host. So a change that leaves their output as it was compiles no crate that uses it. Two packages, and two threads
/// of one script, still get different keys, because code makes the names of its temporary files from them, as the crate
/// `cc` does with 10 attempts. On Linux, a script with the static C runtime runs under the supervisor and gets the same.
/// No macro has that runtime, so that project has a plain macro. Catches an order that each run takes from the host:
/// equal inputs then give another program in each store, and each edit compiles every dependent again. Also catches equal
/// keys in 12 threads, which then make one file. Oracle: the text of a build in an empty store, and the two units that the
/// edits change, by hand: the run of the script of `util`, and `util` with the new comment.
#[cfg(unix)]
#[test]
fn a_script_and_a_macro_walk_a_hash_map_in_one_order() {
    let order = "let order = (0..64).collect::<std::collections::HashSet<u32>>();\n    \
                 let order = order.iter().map(u32::to_string).collect::<Vec<_>>().join(\" \");";
    let script = format!(
        r##"use std::hash::{{BuildHasher, Hasher, RandomState}};
fn main() {{
    println!("cargo::rerun-if-changed=input");
    {order}
    let name = || RandomState::new().build_hasher().finish();
    std::fs::write(std::env::var("OUT_DIR").unwrap() + "/order", format!("{{order}} {{}}", name())).unwrap();
    let threads: Vec<_> = (0..12).map(|_| std::thread::spawn(name)).collect();
    let names = threads.into_iter().map(|thread| thread.join().unwrap());
    assert_eq!(names.collect::<std::collections::BTreeSet<u64>>().len(), 12);
}}
"##
    );
    let expands = format!(
        "#[proc_macro]\npub fn order(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{\n    {order}\n    \
         proc_macro::TokenTree::from(proc_macro::Literal::string(&order)).into()\n}}\n"
    );
    let plain = "#[macro_export]\nmacro_rules! order {\n    () => {\n        \"\"\n    };\n}\n";
    let runtime = "\n[target.\"cfg(all())\"]\nrustflags = [\"-C\", \"target-feature=+crt-static\"]\n";
    let library = "pub const SCRIPT: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/order\"));\n\
                   pub const MACRO: &str = mac::order!();\n";
    let program = "const SCRIPT: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/order\"));\nfn main() {\n    \
                   assert_ne!(SCRIPT, util::SCRIPT);\n    println!(\"{} {} {SCRIPT}\", util::SCRIPT, util::MACRO);\n}\n";
    for (flags, kind, source) in [
        ("", "\n[crates.mac]\nkind = \"proc-macro\"\n", &*expands),
        (runtime, "", plain),
    ]
    .into_iter()
    .take(if cfg!(target_os = "linux") { 2 } else { 1 })
    {
        let scratch = Scratch::new("map-order");
        scratch.root(&["util", "mac", "app"], flags);
        scratch.repeatable();
        scratch.write("mac/subrosa.toml", &format!("[package]\nname = \"mac\"\n{kind}"));
        scratch.write("mac/src/lib.rs", source);
        scratch.write(
            "util/subrosa.toml",
            "[package]\nname = \"util\"\n\n[deps]\nmac = true\n",
        );
        scratch.write("util/src/lib.rs", library);
        scratch.write("app/src/main.rs", program);
        for package in ["util", "app"] {
            scratch.write(&format!("{package}/build.rs"), &script);
            scratch.write(&format!("{package}/input"), "one");
        }
        let first = scratch.sr(&["run", "-p", "app"]);
        let other = scratch.sr_in("other", &["run", "-p", "app"]);
        assert_eq!(other, (Some(0), String::from_utf8(first.stdout).unwrap()));
        scratch.write("util/input", "two");
        scratch.write("util/src/lib.rs", &format!("{library}// A comment.\n"));
        let edited = scratch.sr(&["build", "-p", "app"]);
        assert_eq!(summary(&edited), "profile=dev · 2 compiled, 5 reused\n");
    }
}

/// Contract (Linux and macOS): each run of a script gives the same object of C code with debug data, also when the script
/// generates the code, and when the code includes a header that the script of a dependency wrote. Catches an object that
/// names the output directory of a run: each run gets a new one, so no second run gives equal bytes. The script gives the
/// compiler the prefixes that the crate `cc` takes from `CARGO_TRIM_PATHS_REMAP`. Oracle: the object of the first run. An
/// edit then gives each of the two scripts another run, and it changes no file that they write.
#[cfg(unix)]
#[test]
fn c_code_has_the_same_debug_data_in_each_run() {
    let scratch = Scratch::new("debug-data");
    scratch.root(&["low", "high"], "");
    scratch.repeatable();
    scratch.write("low/subrosa.toml", "[package]\nname = \"low\"\nlinks = \"low\"\n");
    scratch.write("low/src/lib.rs", "");
    scratch.write(
        "high/subrosa.toml",
        "[package]\nname = \"high\"\n\n[deps]\nlow = true\n",
    );
    scratch.write(
        "high/src/main.rs",
        "fn main() {\n    let object = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/high.o\"));\n    \
         print!(\"{}\", object.escape_ascii());\n}\n",
    );
    let low = r#"fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    std::fs::write(format!("{out}/low.h"), "static int low(int x) { return x + 1; }\n").unwrap();
    println!("cargo::metadata=include={out}");
"#;
    let high = r##"fn main() {
    let read = |name| std::env::var(name).unwrap();
    let out = read("OUT_DIR");
    let source = format!("{out}/high.c");
    std::fs::write(&source, "#include <low.h>\nint high(int x) { return low(x); }\n").unwrap();
    let remap = read("CARGO_TRIM_PATHS_REMAP");
    let prefixes = remap.split(':').map(|pair| format!("-fdebug-prefix-map={pair}"));
    let mut cc = std::process::Command::new("cc");
    cc.args(prefixes).args(["-g", "-c", &source, "-o", &format!("{out}/high.o")]);
    assert!(cc.args(["-I", &read("DEP_LOW_INCLUDE")]).status().unwrap().success());
"##;
    let scripts = |end: &str| {
        scratch.write("low/build.rs", &format!("{low}{end}"));
        scratch.write("high/build.rs", &format!("{high}{end}"));
    };
    scripts("}\n");
    let first = scratch.sr(&["run", "-p", "high"]);
    let object = String::from_utf8(first.stdout).unwrap();
    assert!(object.contains("low.h"), "{}", String::from_utf8_lossy(&first.stderr));
    scripts("    println!(\"cargo::rerun-if-changed=build.rs\");\n}\n");
    assert_eq!(scratch.sr_in("other", &["run", "-p", "high"]), (Some(0), object));
}

/// Contract (from an index): registry packages consume artifacts from other packages. Schema-3 index
/// lines and `Cargo.toml` declare the need. `mid`'s build script runs build-dependency binary `tool`, declared with
/// `artifact = "bin"`. It builds for the host and links no library. The script reads Cargo names:
/// `CARGO_BIN_FILE_TOOL_tool` and `CARGO_BIN_FILE_TOOL` for the dependency-named binary. `CARGO_BIN_DIR_TOOL` uses the
/// last binary name's directory. `tool` also holds `aa`. Catches unsupported index schema 3, rejected artifact edges,
/// and artifacts linked as libraries. Catches lowering that omits Cargo.toml artifacts and tree build scripts receiving
/// only subrosa variable names. Also catches two-binary dependencies with missing or incorrect directories, and a
/// compile of the script that finds a variable: each edit of the binary would then compile the script again. Oracle:
/// Cargo 3960fa69b `compiler/artifact.rs`. Its `-Z bindeps` uses the last name's directory for two or three binaries,
/// and gives the variables of a build dependency only to the run of the script.
/// Hand-counted actions are `tool`, `aa`, `mid`'s build-script compile and run, `mid`, and `app`.
#[test]
fn a_registry_package_runs_the_binary_artifact_of_another() {
    let scratch = Scratch::new("artifact");
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let pin = pinned::channel();
    scratch.write(
        "one/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\nmid = \"1\"\n\n[toolchain]\nchannel = \"{pin}\"\n"),
    );
    scratch.write("one/src/main.rs", "fn main() {\n    println!(\"{}\", mid::TEXT);\n}\n");
    let line = |name: &str, deps: &str, digit: char| {
        format!(
            "{{\"name\":\"{name}\",\"vers\":\"1.0.0\",\"deps\":[{deps}],\"cksum\":\"{}\",\"features\":{{}},\
             \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\",\"v\":3}}\n",
            digit.to_string().repeat(64)
        )
    };
    let tool = r#"{"name":"tool","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"build","artifact":["bin"]}"#;
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    scratch.write("registry/to/ol/tool", &line("tool", "", '5'));
    scratch.write("registry/3/m/mid", &line("mid", tool, '6'));
    let (tool, mid) = (registry_tree("tool", '5'), registry_tree("mid", '6'));
    scratch.write(
        &format!("{tool}/Cargo.toml"),
        "[package]\nname = \"tool\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
    );
    scratch.write(
        &format!("{tool}/src/main.rs"),
        "fn main() {\n    println!(\"made by tool\");\n}\n",
    );
    scratch.write(&format!("{tool}/src/bin/aa.rs"), "fn main() {}\n");
    scratch.write(
        &format!("{mid}/Cargo.toml"),
        "[package]\nname = \"mid\"\nversion = \"1.0.0\"\nedition = \"2021\"\nbuild = \"build.rs\"\n\n\
         [build-dependencies]\ntool = { version = \"1\", artifact = \"bin\" }\n",
    );
    scratch.write(&format!("{mid}/build.rs"), RUNS_TOOL);
    scratch.write(&format!("{mid}/src/lib.rs"), "pub const TEXT: &str = env!(\"MADE\");\n");
    let built = build_from_registry(&scratch);
    let locked = "Locked subrosa.lock: added mid 1 1.0.0\nLocked subrosa.lock: added tool 1 1.0.0\n";
    assert_eq!(
        (built.status.code(), summary(&built)),
        (Some(0), format!("{locked}profile=dev · 6 compiled, 0 reused\n")),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let ran = Command::new(scratch.0.join("one/target/debug/app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "made by tool\n");
}

/// Contract: root patches replace same-name edges only when the patch package version matches the requirement, as Cargo
/// does. Other edges retain their registries. One build gives the member patched `foo` 2 and registry `bar` registry
/// `foo` 1. A build script that asks `$CARGO metadata` gets the same two edges. Catches patches taking incompatible edges
/// and causing SR6010, and validators or plans binding `bar`'s edge to the patch. Catches the view that bound no record
/// to a patched edge, so `$CARGO metadata` failed in each build script of a project with a root `[patch]` (2026-12-04).
/// Oracle: Cargo 3960fa69b `PackageRegistry::query` chooses matching patches, otherwise original sources. The program
/// prints values from both linked `foo` versions, then the end of the ID of each `foo` of the metadata, sorted.
#[test]
fn a_patch_takes_only_the_edges_that_its_version_takes() {
    let scratch = Scratch::new("patch-edges");
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let pin = pinned::channel();
    scratch.write(
        "one/subrosa.toml",
        &format!(
            "[package]\nname = \"app\"\n\n[deps]\nfoo = \"2\"\nbar = \"1\"\n\n[toolchain]\nchannel = \"{pin}\"\n\n\
             [patch]\nfoo = {{ path = \"../vendor/foo\" }}\n"
        ),
    );
    scratch.write(
        "one/src/main.rs",
        "fn main() {\n    println!(\"{} {} {}\", foo::V, bar::V, env!(\"FOO\"));\n}\n",
    );
    scratch.write(
        "one/build.rs",
        "fn main() {\n    let cargo = std::env::var(\"CARGO\").unwrap();\n    \
         let out = std::process::Command::new(cargo).args([\"metadata\", \"--format-version\", \"1\"]).output().unwrap();\n    \
         assert!(out.status.success(), \"{}\", String::from_utf8_lossy(&out.stderr));\n    \
         let text = String::from_utf8(out.stdout).unwrap();\n    \
         let mut ids: Vec<&str> = text.split(\"\\\"name\\\":\\\"foo\\\",\\\"pkg\\\":\\\"\").skip(1)\n        \
         .map(|rest| { let id = &rest[..rest.find('\"').unwrap()]; &id[id.rfind('/').unwrap() + 1..] }).collect();\n    \
         ids.sort();\n    println!(\"cargo::rustc-env=FOO={}\", ids.join(\" \"));\n}\n",
    );
    scratch.write(
        "vendor/foo/Cargo.toml",
        "[package]\nname = \"foo\"\nversion = \"2.0.0\"\nedition = \"2021\"\n",
    );
    scratch.write("vendor/foo/src/lib.rs", "pub const V: u32 = 2;\n");
    let foo = r#"{"name":"foo","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}"#;
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    scratch.write("registry/3/f/foo", &registry_line("foo", "", '7'));
    scratch.write("registry/3/b/bar", &registry_line("bar", foo, '8'));
    let (registry_foo, bar) = (registry_tree("foo", '7'), registry_tree("bar", '8'));
    scratch.write(
        &format!("{registry_foo}/Cargo.toml"),
        "[package]\nname = \"foo\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
    );
    scratch.write(&format!("{registry_foo}/src/lib.rs"), "pub const V: u32 = 1;\n");
    scratch.write(
        &format!("{bar}/Cargo.toml"),
        "[package]\nname = \"bar\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\nfoo = \"1\"\n",
    );
    scratch.write(&format!("{bar}/src/lib.rs"), "pub const V: u32 = foo::V;\n");
    let ran = built_app(&scratch);
    assert_eq!(
        String::from_utf8_lossy(&ran.stdout),
        "2 1 crates.io-index#foo@1.0.0 foo#2.0.0\n"
    );
}

/// Contract: paths in registry-package dependencies retain that package's registry, matching manifests published by
/// older Cargo. `mid` uses `leaf = { version = "1", path = "../leaf" }`. Path-only test dependencies change nothing.
/// Catches SR1003 for absent tree paths in registry packages and path dependencies without lock bindings. Oracle: Cargo
/// 3960fa69b `to_dependency_source_id` uses a non-path package's source for path dependencies. The program prints the
/// `leaf` value linked by `mid`.
#[test]
fn a_path_dependency_of_a_registry_package_takes_its_registry() {
    let scratch = Scratch::new("registry-path");
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let pin = pinned::channel();
    scratch.write(
        "one/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\nmid = \"1\"\n\n[toolchain]\nchannel = \"{pin}\"\n"),
    );
    scratch.write("one/src/main.rs", "fn main() {\n    println!(\"{}\", mid::V);\n}\n");
    let leaf = r#"{"name":"leaf","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}"#;
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    scratch.write("registry/le/af/leaf", &registry_line("leaf", "", '7'));
    scratch.write("registry/3/m/mid", &registry_line("mid", leaf, '8'));
    let (leaf, mid) = (registry_tree("leaf", '7'), registry_tree("mid", '8'));
    scratch.write(
        &format!("{leaf}/Cargo.toml"),
        "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
    );
    scratch.write(&format!("{leaf}/src/lib.rs"), "pub const V: u32 = 7;\n");
    scratch.write(
        &format!("{mid}/Cargo.toml"),
        "[package]\nname = \"mid\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n\
         [dependencies]\nleaf = { version = \"1\", path = \"../leaf\" }\n\n\
         [dev-dependencies]\nhelper = { path = \"helper\" }\n",
    );
    scratch.write(&format!("{mid}/src/lib.rs"), "pub const V: u32 = leaf::V;\n");
    let ran = built_app(&scratch);
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "7\n");
}

/// Contract: `CARGO_PKG_README` follows Cargo resolution. Uses explicit manifest `readme`,
/// otherwise the first local `README.md`, `README.txt`, or `README`. Includes members without native readme
/// declarations. A crate reads its readme through it, as `documented` 0.10.0 does with `include_str!(concat!("../",
/// env!("CARGO_PKG_README")))` in the build of zed. Catches empty `CARGO_PKG_README` failing compilation, dropped
/// dependency readme declarations, and incorrect default file order. Oracle: `resolve_package_readme` and
/// `default_readme_from_package_root` of Cargo 3960fa69b, and the output of the program.
#[test]
fn each_package_names_its_readme_as_cargo_resolves_it() {
    let scratch = Scratch::new("readme");
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let pin = pinned::channel();
    scratch.write(
        "one/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\nmid = \"1\"\n\n[toolchain]\nchannel = \"{pin}\"\n"),
    );
    scratch.write("one/README.md", "");
    scratch.write(
        "one/src/main.rs",
        "fn main() {\n    println!(\"{} {} {} {}\", env!(\"CARGO_PKG_README\"), mid::README, mid::TEXT, mid::LEAF);\n}\n",
    );
    let leaf = r#"{"name":"leaf","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}"#;
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    scratch.write("registry/le/af/leaf", &registry_line("leaf", "", '7'));
    scratch.write("registry/3/m/mid", &registry_line("mid", leaf, '8'));
    let (leaf, mid) = (registry_tree("leaf", '7'), registry_tree("mid", '8'));
    scratch.write(
        &format!("{leaf}/Cargo.toml"),
        "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
    );
    for file in ["README", "README.txt"] {
        scratch.write(&format!("{leaf}/{file}"), "");
    }
    scratch.write(
        &format!("{leaf}/src/lib.rs"),
        "pub const README: &str = env!(\"CARGO_PKG_README\");\n",
    );
    scratch.write(
        &format!("{mid}/Cargo.toml"),
        "[package]\nname = \"mid\"\nversion = \"1.0.0\"\nedition = \"2021\"\nreadme = \"docs/intro.md\"\n\n\
         [dependencies]\nleaf = \"1\"\n",
    );
    scratch.write(&format!("{mid}/docs/intro.md"), "intro");
    scratch.write(
        &format!("{mid}/src/lib.rs"),
        "pub const README: &str = env!(\"CARGO_PKG_README\");\n\
         pub const TEXT: &str = include_str!(concat!(\"../\", env!(\"CARGO_PKG_README\")));\n\
         pub const LEAF: &str = leaf::README;\n",
    );
    let ran = built_app(&scratch);
    assert_eq!(
        String::from_utf8_lossy(&ran.stdout),
        "README.md docs/intro.md intro README.txt\n"
    );
}

/// Contract: registry packages build from store trees at `src-v1/<name>-<version>-<checksum>`. rustc and build scripts
/// run there. `CARGO_MANIFEST_DIR` names that tree. An edge of a registry package binds the record of the lock that its
/// requirement takes. A second project on the store reuses each unit, because no unit ID or key holds a path of a
/// project. A lock that holds the inputs replays with no index read, also when the store has not checked its bytes. A
/// tree that the store does not hold is SR4001, with the package and its version. Catches plans stopping at registry
/// dependencies, project-containing unit IDs or keys, and root-relative tree reads. Catches plans resolving new lock
/// bytes against indexes and uncoded missing-tree errors. subrosa `$CARGO metadata` includes every solution tree and
/// treats tree manifests as independent packages. On Windows it gives the same answer in a working directory that names
/// the project in another case. Also catches missing view trees, unbound registry edges, and registry identities
/// formatted as path packages. Catches `[package.metadata]` JSON differing from Cargo. Catches `$CARGO` treating
/// working directories as external when root text differs from the real path. An inherited report must not send an
/// explicit `sr query` to Cargo. The fixture, tree layout and hand counts give the expected results.
/// A cold build compiles and runs `leaf`'s script, then compiles `leaf`, `mid`, and `app`.
#[test]
fn a_registry_package_builds_from_its_tree_and_each_project_shares_it() {
    let scratch = Scratch::new("tree");
    // Each project is a root of its own beside the store.
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let pin = pinned::channel();
    for project in ["one", "two"] {
        scratch.write(
            &format!("{project}/subrosa.toml"),
            &format!("[package]\nname = \"app\"\n\n[deps]\nmid = \"1\"\n\n[toolchain]\nchannel = \"{pin}\"\n"),
        );
        scratch.write(
            &format!("{project}/src/main.rs"),
            "fn main() {\n    println!(\"{}\", mid::text());\n}\n",
        );
    }
    let leaf = r#"{"name":"leaf","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}"#;
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    scratch.write("registry/le/af/leaf", &registry_line("leaf", "", '1'));
    scratch.write("registry/3/m/mid", &registry_line("mid", leaf, '2'));
    let leaf = registry_tree("leaf", '1');
    scratch.write(
        &format!("{leaf}/Cargo.toml"),
        "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\nedition = \"2021\"\nbuild = \"build.rs\"\n",
    );
    scratch.write(
        &format!("{leaf}/build.rs"),
        "fn main() {\n    let data = std::fs::read_to_string(\"data.txt\").unwrap();\n    \
         println!(\"cargo::rustc-check-cfg=cfg(built)\");\n    \
         println!(\"cargo::rustc-cfg=built\");\n    assert_eq!(data, \"from leaf\");\n}\n",
    );
    scratch.write(&format!("{leaf}/data.txt"), "from leaf");
    scratch.write(
        &format!("{leaf}/src/lib.rs"),
        "pub const DATA: &str = include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/data.txt\"));\n\
         pub const BUILT: bool = cfg!(built);\n",
    );
    let mid = registry_tree("mid", '2');
    scratch.write(
        &format!("{mid}/Cargo.toml"),
        "[package]\nname = \"mid\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\nleaf = \"1\"\n\n\
         [package.metadata.api]\nzone = { b = 1, a = [true, 1.5, \"s\"] }\nreleased = 1979-05-27T07:32:00Z\n",
    );
    scratch.write(
        &format!("{mid}/src/lib.rs"),
        "pub fn text() -> String {\n    format!(\"{} {}\", leaf::DATA, leaf::BUILT)\n}\n",
    );
    let build = |project: &str, index: &str| {
        let index = format!("index={}", scratch.0.join(index).display());
        let mut command = scratch.command(&["build", "--set", &index]);
        command.current_dir(scratch.0.join(project)).output().unwrap()
    };
    let one = build("one", "registry");
    let locked = "Locked subrosa.lock: added leaf 1 1.0.0\nLocked subrosa.lock: added mid 1 1.0.0\n";
    assert_eq!(
        (one.status.code(), summary(&one)),
        (Some(0), format!("{locked}profile=dev · 5 compiled, 0 reused\n")),
        "{}",
        String::from_utf8_lossy(&one.stderr)
    );
    let ran = Command::new(scratch.0.join("one/target/debug/app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "from leaf true\n");
    // Resolved views include every tree. subrosa `$CARGO metadata` returns each solution package and treats tree manifests
    // as standalone packages, including `[package.metadata]`.
    let index = format!("index={}", scratch.0.join("registry").display());
    let report = scratch.0.join("op/0.cargo");
    let query = scratch
        .command(&["query", "--view", "resolved", "--format", "json", "--set", &index])
        .current_dir(scratch.0.join("one"))
        .env("SUBROSA_CARGO_REPORT", &report)
        .env("SUBROSA_TOOLCHAIN_CARGO", cargo::path())
        .output()
        .unwrap();
    assert_eq!(
        query.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&query.stderr)
    );
    let facts = String::from_utf8(query.stdout).unwrap();
    let view = facts.lines().next().unwrap();
    assert!(view.contains("\"missing\":[\"compiler-facts\"]"), "{view}");
    fs::create_dir_all(scratch.0.join("op")).unwrap();
    fs::write(scratch.0.join("op/facts"), facts).unwrap();
    let ask_in = |dir: &Path, args: &[&str]| {
        let output = Command::new(crate::support::as_cargo())
            .args(args)
            .current_dir(dir)
            .env("SUBROSA_CARGO_REPORT", &report)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let ask = |args: &[&str]| ask_in(&scratch.0.join("one"), args);
    let registry = "registry+https://github.com/rust-lang/crates.io-index";
    let full = ask(&["metadata", "--format-version", "1"]);
    // Windows keeps the spelling of a working directory, so another case of the project names the same project.
    #[cfg(windows)]
    {
        let upper = scratch.0.join("one").display().to_string().to_uppercase();
        assert_eq!(ask_in(Path::new(&upper), &["metadata", "--format-version", "1"]), full);
    }
    let node = format!("{{\"id\":\"{registry}#mid@1.0.0\",\"dependencies\":[\"{registry}#leaf@1.0.0\"]");
    let record = format!(
        "\"id\":\"{registry}#mid@1.0.0\",\"license\":null,\"license_file\":null,\"description\":null,\"source\":\"{registry}\""
    );
    assert!(full.contains(&node) && full.contains(&record), "{full}");
    // The directory of the tree, one component at a time, so its separators are those of the host.
    let tree_dir = mid.split('/').fold(scratch.0.clone(), |path, part| path.join(part));
    let manifest = tree_dir.join("Cargo.toml");
    let manifest = manifest.to_str().unwrap();
    let lone = ask(&[
        "metadata",
        "--format-version",
        "1",
        "--no-deps",
        "--manifest-path",
        manifest,
    ]);
    let members = format!("\"workspace_members\":[\"{registry}#mid@1.0.0\"]");
    // JSON escapes each backslash of a Windows path.
    let root = format!(
        "\"workspace_root\":\"{}\"",
        tree_dir.display().to_string().replace('\\', "\\\\")
    );
    assert!(lone.contains(&members) && lone.contains(&root), "{lone}");
    let located = ask(&[
        "locate-project",
        "--manifest-path",
        manifest,
        "--message-format",
        "plain",
    ]);
    assert_eq!(located, format!("{manifest}\n"));
    // Cargo gives the `[package.metadata]` of the same manifest: keys in order, and the datetime as `toml` writes it.
    // It reads the configuration of the home of the host, and runs no wrapper of rustc that it names.
    let cargo = Command::new(cargo::path())
        .env("RUSTC_WRAPPER", "")
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
            "--manifest-path",
            manifest,
        ])
        .output()
        .unwrap();
    let cargo = String::from_utf8(cargo.stdout).unwrap();
    let table = |answer: &str| {
        let start = answer.find("\"metadata\":").unwrap();
        let rest = answer.get(start..).unwrap();
        rest.get(..rest.find(",\"publish\"").unwrap()).unwrap().to_owned()
    };
    assert_eq!(table(&lone), table(&cargo));
    assert!(table(&cargo).contains("$__toml_private_datetime"), "{cargo}");
    // After notes disappear, copied lock `one` has unchecked bytes. No index exists to resolve it.
    fs::copy(scratch.0.join("one/subrosa.lock"), scratch.0.join("two/subrosa.lock")).unwrap();
    fs::remove_dir_all(scratch.0.join("store/locks-v1")).unwrap();
    let two = build("two", "none");
    assert_eq!(
        (two.status.code(), summary(&two)),
        (Some(0), "profile=dev · 0 compiled, 5 reused\n".to_owned()),
        "{}",
        String::from_utf8_lossy(&two.stderr)
    );
    fs::rename(scratch.0.join(&leaf), scratch.0.join("store/src-v1/gone")).unwrap();
    let gone = build("two", "none");
    let stderr = String::from_utf8_lossy(&gone.stderr);
    assert_eq!(gone.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.starts_with("error[SR4001]: the source of `leaf 1.0.0` is not in the store\n"),
        "{stderr}"
    );
}

/// Contract: `$CARGO locate-project --workspace` finds the project from the directory of the program of a build script,
/// because Cargo keeps that directory below the root. A run that got this path serves its checkout alone. Catches a
/// refused question of the build script of `system-deps` 10.0.0, and a second project on the store that takes the path of
/// the first one. Oracle: Cargo 1.101, whose script runs from `target/debug/build/<name>`, and the directory of each project.
#[test]
fn a_registry_build_script_finds_the_project_from_the_directory_of_its_program() {
    let scratch = Scratch::new("own-program");
    // Each project is a root of its own beside the store.
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    scratch.write("registry/le/af/leaf", &registry_line("leaf", "", '1'));
    let leaf = registry_tree("leaf", '1');
    scratch.write(
        &format!("{leaf}/Cargo.toml"),
        "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\nedition = \"2021\"\nbuild = \"build.rs\"\n",
    );
    scratch.write(
        &format!("{leaf}/build.rs"),
        r#"fn main() {
    let program = std::env::args_os().next().unwrap();
    let asked = std::process::Command::new(std::env::var_os("CARGO").unwrap())
        .args(["locate-project", "--workspace", "--message-format=plain"])
        .current_dir(std::path::Path::new(&program).parent().unwrap())
        .output()
        .unwrap();
    println!("cargo::rustc-env=MANIFEST={}", String::from_utf8(asked.stdout).unwrap().trim_end());
}
"#,
    );
    scratch.write(
        &format!("{leaf}/src/lib.rs"),
        "pub const MANIFEST: &str = env!(\"MANIFEST\");\n",
    );
    let index = format!("index={}", scratch.0.join("registry").display());
    for project in ["one", "two"] {
        scratch.write(
            &format!("{project}/subrosa.toml"),
            &format!(
                "[package]\nname = \"app\"\n\n[deps]\nleaf = \"1\"\n\n[toolchain]\nchannel = \"{}\"\n",
                pinned::channel()
            ),
        );
        scratch.write(
            &format!("{project}/src/main.rs"),
            "fn main() {\n    print!(\"{}\", leaf::MANIFEST);\n}\n",
        );
        let root = scratch.0.join(project);
        let mut build = scratch.command(&["build", "--set", &index]);
        let built = build.current_dir(&root).output().unwrap();
        assert_eq!(
            built.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let ran = Command::new(root.join("target/debug/app")).output().unwrap();
        let manifest = PathBuf::from(String::from_utf8(ran.stdout).unwrap());
        assert_eq!(manifest.file_name(), Some("Cargo.toml".as_ref()));
        // macOS and Windows give one directory more than one spelling.
        let named = fs::canonicalize(manifest.parent().unwrap()).unwrap();
        assert_eq!(named, fs::canonicalize(&root).unwrap());
    }
}

/// Contract: on macOS, the script of a locked package that starts a program of the system keeps its result, as under
/// Cargo. No such program loads the tracer. The key holds each variable of the script, so a changed one runs it again.
/// The user of a member edits the inputs of its script, so that script needs a complete record and runs again. Catches a
/// `configure` that runs again in each command, as that of `tikv-jemalloc-sys` for 17 to 26 s (2026-12-26), and a result
/// that ignores the environment. Oracle: Cargo runs neither script again, and only the package of the lock is sealed.
#[cfg(target_os = "macos")]
#[test]
fn a_locked_script_that_starts_a_program_of_macos_keeps_its_result() {
    let scratch = Scratch::new("system-program");
    // The project is a root of its own beside the store.
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let script = "fn main() {\n    let shell = std::process::Command::new(\"/bin/sh\").args([\"-c\", \"exit 0\"]).status();\n    \
                  assert!(shell.unwrap().success());\n}\n";
    let leaf = registry_tree("leaf", '1');
    let manifest = "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\nedition = \"2021\"\nbuild = \"build.rs\"\n";
    let app = |flags: &str| {
        format!(
            "[package]\nname = \"app\"\n\n[deps]\nleaf = \"1\"\n\n[env]\nCFLAGS = \"{flags}\"\n\n[toolchain]\nchannel = \"{}\"\n",
            pinned::channel()
        )
    };
    for (path, text) in [
        ("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}"),
        ("registry/le/af/leaf", &registry_line("leaf", "", '1')),
        (&format!("{leaf}/Cargo.toml"), manifest),
        (&format!("{leaf}/build.rs"), script),
        (&format!("{leaf}/src/lib.rs"), ""),
        ("one/subrosa.toml", &app("-O1")),
        ("one/src/main.rs", "fn main() {}\n"),
    ] {
        scratch.write(path, text);
    }
    let index = format!("index={}", scratch.0.join("registry").display());
    let build = || {
        let mut command = scratch.command(&["build", "--set", &index]);
        let built = command.current_dir(scratch.0.join("one")).output().unwrap();
        assert_eq!(
            built.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        summary(&built)
    };
    build();
    assert_eq!(build(), "profile=dev · 0 compiled, 4 reused\n");
    scratch.write("one/subrosa.toml", &app("-O2"));
    assert_eq!(build(), "profile=dev · 1 compiled, 3 reused\n");
    scratch.write("one/build.rs", script);
    build();
    assert_eq!(build(), "profile=dev · 1 compiled, 5 reused\n");
}

/// Contract: on macOS, the script of a member that starts a developer tool of `/usr/bin` keeps its result, and what the
/// tool reads is an input of the script. The launcher there loads no tracer, so subrosa starts the tool of the selected
/// developer directory in its place, also when another tool starts it. The tool gets what its launcher gives it, also
/// from a `DEVELOPER_DIR` that names an application through a link. `cc -g` starts `dsymutil`, which lists each directory
/// above its output. Catches a script of `make` that runs again in each build or after each new file beside the project,
/// and the old result after a change of a header that only `cc` reads. Oracle: the output of `/usr/bin/make`.
#[cfg(target_os = "macos")]
#[test]
fn a_script_that_starts_the_developer_tools_of_macos_keeps_its_result() {
    let scratch = Scratch::new("developer-tools");
    scratch.root(&["app"], "");
    for (path, text) in [
        ("app/subrosa.toml", "[package]\nname = \"app\"\n"),
        (
            "app/src/main.rs",
            "fn main() {\n    print!(\"{}\", env!(\"MADE\"));\n}\n",
        ),
        ("app/value.c", "#include \"value.h\"\nVALUE\n"),
        ("app/debug.c", "int main(void) { return 0; }\n"),
        (
            "app/value.mk",
            "$(info $(MAKE)|$(SDKROOT)|$(CPATH)|$(DEVELOPER_DIR))\nall:\n\tcc -E -P value.c\n",
        ),
        (
            "app/build.rs",
            "use std::process::Command;\nfn main() {\n    \
             let made = Command::new(\"make\").args([\"-s\", \"-f\", \"value.mk\"]).output();\n    \
             let made = String::from_utf8(made.unwrap().stdout).unwrap();\n    \
             println!(\"cargo::rustc-env=MADE={}\", made.replace('\\n', \";\"));\n    \
             let out = std::env::var(\"OUT_DIR\").unwrap() + \"/debug\";\n    \
             assert!(Command::new(\"cc\").args([\"-g\", \"debug.c\", \"-o\", &out]).status().unwrap().success());\n}\n",
        ),
    ] {
        scratch.write(path, text);
    }
    let selected = Command::new("xcode-select").arg("--print-path").output().unwrap();
    let mut selected = PathBuf::from(String::from_utf8(selected.stdout).unwrap().trim());
    if let Some(app) = selected.ancestors().find(|dir| dir.extension() == Some("app".as_ref())) {
        let link = scratch.0.join("Xcode.app");
        std::os::unix::fs::symlink(app, &link).unwrap();
        selected = link;
    }
    for (value, developer) in [("1", None), ("2", None), ("2", Some(&selected))] {
        scratch.write("app/value.h", &format!("#define VALUE {value}\n"));
        let give = |command: &mut Command| {
            command
                .env("PATH", "/usr/bin:/bin")
                .envs(developer.map(|dir| ("DEVELOPER_DIR", dir)));
        };
        let mut make = Command::new("/usr/bin/make");
        give(
            make.env_clear()
                .args(["-s", "-f", "value.mk"])
                .current_dir(scratch.0.join("app")),
        );
        let made = String::from_utf8(make.output().unwrap().stdout).unwrap();
        assert!(made.ends_with(&format!("\n{value}\n")), "{made}");
        let run = || {
            let mut command = scratch.command(&["run"]);
            give(&mut command);
            let output = command.output().unwrap();
            assert_eq!(output.stdout, made.replace('\n', ";").as_bytes(), "{output:?}");
            summary(&output)
        };
        run();
        scratch.write(&format!("beside-{value}"), "");
        assert_eq!(run(), "profile=dev · 0 compiled, 3 reused\n");
    }
}

/// The line of `cfg-if 1.0.4` in the index of crates.io, recorded 2026-10-22, and the SHA-256 of its archive in
/// `tests/fixtures/gzip/cfg-if-1.0.4.crate`.
pub(super) const CFG_IF: &str = concat!(
    r#"{"name":"cfg-if","vers":"1.0.4","deps":[{"name":"core","req":"^1.0.0","features":[],"optional":true,"#,
    r#""default_features":true,"target":null,"kind":"normal","package":"rustc-std-workspace-core"}],"#,
    r#""cksum":"9330f8b2ff13f34540b44e946ef35111825727b38d33286ef986142615121801","#,
    r#""features":{"rustc-dep-of-std":["core"]},"yanked":false,"rust_version":"1.32","pubtime":"2025-10-15T08:12:46Z"}"#,
    "\n"
);

/// The archive of `cfg-if` 1.0.4, whose index line is [`CFG_IF`].
pub(super) const CFG_IF_ARCHIVE: &[u8] = include_bytes!("../fixtures/gzip/cfg-if-1.0.4.crate");

/// Contract: cold builds download missing plan trees from registry `config.json` `dl` URLs. Verify
/// streamed archives against locks, then build them. `cfg-if` comes from `corp`, a registry of `[registries]`. The
/// build downloads no tree that its plan does not read: `zzz`, of crates.io, applies on no target of the host. A second
/// build makes no request, and a second project on the store compiles nothing. The resolved view names the URL of
/// `corp`. A third project with another `corp` URL shares trees but recompiles units. Its
/// build script receives `sparse+<url>/` in `RUST_BUILD_FACTS`. An archive that the origin does not serve is SR7004,
/// and one whose bytes differ from the lock is SR4008. Neither publishes a tree. A refused archive runs none of its
/// code: an archive of `sr package` whose build script writes a marker into its `OUT_DIR` builds, and one of other bytes under that lock
/// is SR4008 with no tree and no marker. Offline builds send no requests.
/// Missing trees cause SR7007 naming versions. Stores holding every tree build successfully. `sr fetch` stores every
/// locked tree, so later offline builds send no requests. Offline fetch names every missing tree. A stored tree
/// whose manifest does not parse is SR1001 for `sr fetch`, which downloads no tree for it. In JSON, `sr fetch` ends
/// with one `fetch` record of its counts. Catches SR4001 for URL indexes, repeated downloads, downloads of unused
/// trees, and incorrect `dl` expansion. Catches unfetched configured registries and unit IDs using registry names
/// instead of URLs. Also catches crates.io facts applied to other registries and publication of bytes absent from the
/// lock, and a build script of a refused archive that runs. Catches offline requests, missing-tree diagnostics without
/// names, and fetches omitting locked trees. Catches a fetch that takes a manifest error for a lacked tree, and a
/// `fetch` record that swaps its counts. Oracle: cfg-if 1.0.4 archive and crates.io index line, origin log,
/// hand-counted build summaries, the SHA-256 of each archive of `sr package`, and Cargo 3960fa69b `SourceId::as_url`.
#[test]
fn a_cold_build_downloads_each_tree_that_its_plan_reads() {
    let scratch = Scratch::new("download");
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let registry = scratch.0.join("registry");
    let served = registry.clone();
    let (url, log) = origin::origin(
        move |asked| match fs::read(served.join(asked.path.trim_start_matches('/'))) {
            Ok(bytes) => (200, Vec::new(), bytes),
            Err(_) => (404, Vec::new(), Vec::new()),
        },
    );
    scratch.write(
        "registry/corp/config.json",
        &format!("{{\"dl\":\"{url}/dl/{{crate}}-{{version}}.crate\"}}"),
    );
    // The origin serves no archive at the `dl` of crates.io.
    scratch.write("registry/config.json", &format!("{{\"dl\":\"{url}/crates-io\"}}"));
    scratch.write("registry/corp/cf/g-/cfg-if", CFG_IF);
    let zzz = CFG_IF.replace("cfg-if", "zzz").replace("1.0.4", "1.0.0");
    scratch.write("registry/3/z/zzz", &zzz);
    fs::create_dir_all(registry.join("dl")).unwrap();
    fs::write(registry.join("dl/cfg-if-1.0.4.crate"), CFG_IF_ARCHIVE).unwrap();
    let pin = pinned::channel();
    for project in ["one", "two"] {
        scratch.write(
            &format!("{project}/subrosa.toml"),
            &format!(
                "[package]\nname = \"app\"\n\n[deps]\ncfg-if = {{ registry = \"corp\", version = \"1\" }}\n\
                 zzz = {{ version = \"1\", when = \"cfg(target_os = \\\"none\\\")\" }}\n\n\
                 [registries]\ncorp = {{ index = \"{url}/corp\" }}\n\n[toolchain]\nchannel = \"{pin}\"\n"
            ),
        );
        scratch.write(
            &format!("{project}/src/main.rs"),
            "cfg_if::cfg_if! {\n    if #[cfg(any())] {\n        const ON: bool = true;\n    } else {\n        \
             const ON: bool = false;\n    }\n}\n\nfn main() {\n    println!(\"{ON}\");\n}\n",
        );
    }
    let build = |project: &str| {
        let index = format!("index={url}");
        let mut command = scratch.command(&["build", "--set", &index]);
        command.current_dir(scratch.0.join(project)).output().unwrap()
    };
    let downloads = || {
        (origin::taken(&log).into_iter())
            .filter(|line| line.starts_with("/dl/"))
            .collect::<Vec<_>>()
    };
    let one = build("one");
    let locked = "Locked subrosa.lock: added cfg-if 1 (registry corp) 1.0.4\nLocked subrosa.lock: added zzz 1 1.0.0\n";
    assert_eq!(
        (one.status.code(), summary(&one)),
        (Some(0), format!("{locked}profile=dev · 2 compiled, 0 reused\n")),
        "{}",
        String::from_utf8_lossy(&one.stderr)
    );
    assert_eq!(downloads(), ["/dl/cfg-if-1.0.4.crate 200"]);
    let ran = Command::new(scratch.0.join("one/target/debug/app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "false\n");
    let warm = build("one");
    assert_eq!(summary(&warm), "profile=dev · 0 compiled, 2 reused\n");
    assert_eq!(origin::taken(&log), Vec::<String>::new());
    fs::copy(scratch.0.join("one/subrosa.lock"), scratch.0.join("two/subrosa.lock")).unwrap();
    let two = build("two");
    assert_eq!(summary(&two), "profile=dev · 0 compiled, 2 reused\n");
    assert_eq!(downloads(), Vec::<String>::new());
    let index = format!("index={url}");
    let resolved = { scratch.command(&["query", "--view", "resolved", "--format", "json", "--set", &index]) }
        .current_dir(scratch.0.join("one"))
        .output()
        .unwrap();
    let corp = format!(r#"{{"type":"registry","name":"corp","index":"{url}/corp"}}"#);
    let resolved = String::from_utf8_lossy(&resolved.stdout).into_owned();
    assert!(resolved.lines().any(|line| line == corp), "{resolved}");
    // `corp` at another URL is another registry: the same archive shares its tree, and each unit of it is new. A build
    // script gets its build dependency with the source that Cargo gives it. The published manifest of `mid` names
    // `cfg-if` of its own registry by the URL of its index (`registry-index`), as Cargo writes it.
    scratch.write(
        "registry/other/config.json",
        &format!("{{\"dl\":\"{url}/dl/{{crate}}-{{version}}.crate\"}}"),
    );
    scratch.write("registry/other/cf/g-/cfg-if", CFG_IF);
    let edge = r#"{"name":"cfg-if","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}"#;
    scratch.write(
        "registry/other/3/m/mid",
        &format!(
            r#"{{"name":"mid","vers":"1.0.0","deps":[{edge}],"cksum":"{}","features":{{}},"yanked":false,"pubtime":"2026-01-01T00:00:00Z"}}{}"#,
            "7".repeat(64),
            "\n"
        ),
    );
    let mid = format!("store/src-v1/mid-1.0.0-{}", "7".repeat(32));
    scratch.write(
        &format!("{mid}/Cargo.toml"),
        &format!(
            "[package]\nname = \"mid\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\n\
             cfg-if = {{ version = \"1\", registry-index = \"sparse+{url}/other/\" }}\n"
        ),
    );
    scratch.write(&format!("{mid}/src/lib.rs"), "pub use cfg_if::cfg_if;\n");
    scratch.write(
        "three/subrosa.toml",
        &format!(
            "[package]\nname = \"app\"\n\n[deps]\ncfg-if = {{ registry = \"corp\", version = \"1\" }}\n\
             mid = {{ registry = \"corp\", version = \"1\" }}\n\n\
             [build-deps]\ncfg-if = {{ registry = \"corp\", version = \"1\" }}\n\n\
             [registries]\ncorp = {{ index = \"{url}/other\" }}\n\n[toolchain]\nchannel = \"{pin}\"\n"
        ),
    );
    scratch.write(
        "three/build.rs",
        "fn main() {\n    let facts = std::fs::read_to_string(std::env::var(\"RUST_BUILD_FACTS\").unwrap()).unwrap();\n    \
         println!(\"cargo::rustc-env=FACTS={facts}\");\n}\n",
    );
    scratch.write(
        "three/src/main.rs",
        "cfg_if::cfg_if! {\n    if #[cfg(any())] {\n        const ON: bool = true;\n    } else {\n        \
         const ON: bool = false;\n    }\n}\n\nfn main() {\n    println!(\"{ON} {}\", env!(\"FACTS\"));\n}\n",
    );
    let three = build("three");
    assert_eq!(
        (three.status.code(), summary(&three)),
        (
            Some(0),
            "Locked subrosa.lock: added cfg-if 1 (registry corp) 1.0.4\nLocked subrosa.lock: added mid 1 (registry corp) 1.0.0\n\
             profile=dev · 6 compiled, 0 reused\n"
                .to_owned()
        ),
        "{}",
        String::from_utf8_lossy(&three.stderr)
    );
    assert_eq!(downloads(), Vec::<String>::new());
    let ran = Command::new(scratch.0.join("three/target/debug/app")).output().unwrap();
    let source = format!(r#""package":"cfg-if","version":"1.0.4","source":"sparse+{url}/other/","#);
    assert!(String::from_utf8_lossy(&ran.stdout).contains(&source), "{ran:?}");

    let tree = scratch
        .0
        .join("store/src-v1/cfg-if-1.0.4-9330f8b2ff13f34540b44e946ef35111");
    let fresh = |archive: Option<&[u8]>| {
        drop(subrosa::sys::fs::remove_protected(&tree));
        fs::remove_dir_all(scratch.0.join("store/state")).unwrap();
        match archive {
            Some(bytes) => fs::write(registry.join("dl/cfg-if-1.0.4.crate"), bytes).unwrap(),
            None => fs::remove_file(registry.join("dl/cfg-if-1.0.4.crate")).unwrap(),
        }
        let output = build("one");
        let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(!tree.exists());
        stderr.lines().next().unwrap_or_default().to_owned()
    };
    let longer = [CFG_IF_ARCHIVE, b"\0"].concat();
    assert_eq!(
        fresh(Some(&longer)),
        "error[SR4008]: the archive of `cfg-if 1.0.4` is refused: the archive has the checksum \
         sha256:00265660d20046871d3d1856b0aeafbe1545807b5b5748120cbdb2ec188568bf, not \
         sha256:9330f8b2ff13f34540b44e946ef35111825727b38d33286ef986142615121801"
    );
    let gone = fresh(None);
    let address = url.trim_start_matches("http://");
    assert_eq!(
        gone,
        format!("error[SR7004]: cannot fetch `{url}/dl/cfg-if-1.0.4.crate`: {address} answered 404")
    );
    // Offline, a build sends no request: a tree that the store lacks is SR7007, and with the tree it builds.
    let offline = || {
        origin::taken(&log);
        let output = { scratch.command(&["build", "--offline", "--set", &index]) }
            .current_dir(scratch.0.join("one"))
            .output()
            .unwrap();
        assert_eq!(origin::taken(&log), Vec::<String>::new());
        output
    };
    let missing = offline();
    let stderr = String::from_utf8_lossy(&missing.stderr).replace("\r\n", "\n");
    assert!(
        stderr
            .starts_with("error[SR7007]: the source of `cfg-if 1.0.4` is not in the store, and subrosa runs offline\n"),
        "{stderr}"
    );
    fs::write(registry.join("dl/cfg-if-1.0.4.crate"), CFG_IF_ARCHIVE).unwrap();
    assert_eq!(build("one").status.code(), Some(0));
    fs::remove_dir_all(scratch.0.join("store/state")).unwrap();
    let built = offline();
    assert_eq!(
        built.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    // `sr fetch` puts each tree of the lock of `three` in the store. Offline it names each one that the store lacks.
    drop(subrosa::sys::fs::remove_protected(&tree));
    let run = |args: &[&str]| {
        origin::taken(&log);
        let output = { scratch.command(&[args, &["--set", &index]].concat()) }
            .current_dir(scratch.0.join("three"))
            .output()
            .unwrap();
        (output, origin::taken(&log))
    };
    let (checked, requests) = run(&["fetch", "--offline"]);
    let stderr = String::from_utf8_lossy(&checked.stderr).replace("\r\n", "\n");
    assert!(
        stderr
            .starts_with("error[SR7007]: the source of `cfg-if 1.0.4` is not in the store, and subrosa runs offline\n"),
        "{stderr}"
    );
    assert_eq!(requests, Vec::<String>::new());
    let (fetched, requests) = run(&["fetch"]);
    assert_eq!(
        (fetched.status.code(), summary(&fetched)),
        (
            Some(0),
            "Finished fetch · 1 lock, 2 sources, 0 toolchain components\n".to_owned()
        ),
        "{}",
        String::from_utf8_lossy(&fetched.stderr)
    );
    assert_eq!(requests, ["/dl/cfg-if-1.0.4.crate 200", "/other/config.json 200"]);
    // JSON gives the same counts in one `fetch` record, which ends stdout.
    let (json, _) = run(&["--format", "json", "fetch"]);
    let stdout = String::from_utf8_lossy(&json.stdout);
    assert_eq!(
        stdout.lines().last(),
        Some(r#"{"type":"fetch","locks":1,"sources":2,"components":0}"#),
        "{stdout}"
    );
    fs::remove_dir_all(scratch.0.join("store/state")).unwrap();
    let (built, requests) = run(&["build", "--offline"]);
    assert_eq!(
        built.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    assert_eq!(requests, Vec::<String>::new());
    // A stored tree whose manifest does not parse is that error, and `sr fetch` downloads no tree for it.
    scratch.write(&format!("{mid}/Cargo.toml"), "[");
    let (damaged, requests) = run(&["fetch", "--offline"]);
    let stderr = String::from_utf8_lossy(&damaged.stderr).replace("\r\n", "\n");
    let error = format!(
        "error[SR1001]: `{}/Cargo.toml` is not valid TOML",
        mid.strip_prefix("store/").unwrap()
    );
    assert!(stderr.starts_with(&error), "{stderr}");
    assert_eq!((damaged.status.code(), requests), (Some(1), Vec::<String>::new()));
    // A refused archive runs none of its code. The build script of `util` writes `ran` into its `OUT_DIR`, the place
    // that its write rule lets it write. Its archive of `sr package` builds from `corp`, and the script runs. Under that
    // lock, an archive of `util` with other bytes is SR4008. The store holds no tree of it, and its build script does
    // not run.
    let ran = || {
        let mut dirs = scratch.outputs();
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(&dir).unwrap().flatten() {
                match entry.file_type().unwrap().is_dir() {
                    true => dirs.push(entry.path()),
                    false if entry.file_name() == "ran" => return true,
                    false => {}
                }
            }
        }
        false
    };
    scratch.write(
        "util/subrosa.toml",
        &format!(
            "[package]\nname = \"util\"\nversion = \"0.1.0\"\nlicense = \"MIT\"\ndescription = \"Marks.\"\n\
             publish = [\"crates-io\"]\n\n[toolchain]\nchannel = \"{pin}\"\n"
        ),
    );
    scratch.write(
        "util/build.rs",
        "fn main() {\n    let out = std::path::PathBuf::from(std::env::var_os(\"OUT_DIR\").unwrap());\n    \
         std::fs::write(out.join(\"ran\"), \"ran\").unwrap();\n}\n",
    );
    let packaged = |lib: &str| {
        scratch.write("util/src/lib.rs", lib);
        let output = { scratch.command(&["package", "--no-verify", "--offline"]) }
            .current_dir(scratch.0.join("util"))
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        fs::read(scratch.0.join("util/target/package/util-0.1.0.crate")).unwrap()
    };
    let (genuine, altered) = (
        packaged("pub const MARK: u8 = 1;\n"),
        packaged("pub const MARK: u8 = 2;\n"),
    );
    let sha256 = |bytes: &[u8]| subrosa::digest::Sha256::of(bytes).hex().digits(64).to_owned();
    scratch.write(
        "registry/corp/ut/il/util",
        &format!(
            r#"{{"name":"util","vers":"0.1.0","deps":[],"cksum":"{}","features":{{}},"yanked":false,"pubtime":"2026-01-01T00:00:00Z"}}{}"#,
            sha256(&genuine),
            "\n"
        ),
    );
    scratch.write(
        "four/subrosa.toml",
        &format!(
            "[package]\nname = \"four\"\n\n[deps]\nutil = {{ registry = \"corp\", version = \"0.1\" }}\n\n\
             [registries]\ncorp = {{ index = \"{url}/corp\" }}\n\n[toolchain]\nchannel = \"{pin}\"\n"
        ),
    );
    scratch.write(
        "four/src/main.rs",
        "fn main() {\n    println!(\"{}\", util::MARK);\n}\n",
    );
    fs::write(registry.join("dl/util-0.1.0.crate"), &genuine).unwrap();
    let built = build("four");
    assert_eq!(
        (built.status.code(), ran()),
        (Some(0), true),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    // A store with no result runs each build script that it builds, so a tree of the refused bytes would run it.
    subrosa::sys::fs::remove_protected(&scratch.0.join("store")).unwrap();
    let digest = subrosa::digest::Sha256::of(&genuine).hex();
    let util = scratch.0.join(format!("store/src-v1/util-0.1.0-{}", digest.digits(32)));
    fs::write(registry.join("dl/util-0.1.0.crate"), &altered).unwrap();
    let refused = build("four");
    let stderr = String::from_utf8_lossy(&refused.stderr).replace("\r\n", "\n");
    let first = format!(
        "error[SR4008]: the archive of `util 0.1.0` is refused: the archive has the checksum sha256:{}, not sha256:{}",
        sha256(&altered),
        sha256(&genuine)
    );
    assert_eq!(
        (refused.status.code(), stderr.lines().next(), util.exists(), ran()),
        (Some(1), Some(first.as_str()), false, false),
        "{stderr}"
    );
}

/// Contract: `sr fetch` reads each lock as a plan reads it. Matching committed locks replay
/// without index reads, including stores with unchecked lock bytes. Cold `sr fetch --locked` requests only index
/// `config.json` and archives. Each tree of the lock is then in the store: two archives of one registry and the trees
/// of two git revisions, which acquire at once. A tree that two registries lock downloads once, from the first
/// registry. A tree that the locks of two domains hold is one source. Catches fetches validating lock bytes against
/// indexes, causing one index read per package. Catches missing locked trees after fetch, also a tree whose
/// acquisition another one hides, a second acquisition of one tree, and a tree counted once for each lock. Oracle: the
/// log of the origin, the archives of cfg-if 1.0.4 and tiny 0.1.0 with their lines of the index, and `git rev-parse`
/// of each repository.
#[test]
fn a_cold_locked_fetch_reads_no_index() {
    let scratch = Scratch::new("fetch-replay");
    let served = scratch.0.join("registry");
    let (url, log) = origin::origin(
        move |asked| match fs::read(served.join(asked.path.trim_start_matches('/'))) {
            Ok(bytes) => (200, Vec::new(), bytes),
            Err(_) => (404, Vec::new(), Vec::new()),
        },
    );
    scratch.write(
        "registry/config.json",
        &format!("{{\"dl\":\"{url}/dl/{{crate}}-{{version}}.crate\"}}"),
    );
    scratch.write("registry/cf/g-/cfg-if", CFG_IF);
    scratch.write(
        "registry/ti/ny/tiny",
        "{\"name\":\"tiny\",\"vers\":\"0.1.0\",\"deps\":[],\"cksum\":\
         \"8060b029cf72d5c25f6c9b156761f084ea26dc32f3472ae06dde84930765e68a\",\"features\":{},\"yanked\":false,\
         \"pubtime\":\"2026-01-01T00:00:00Z\"}\n",
    );
    let fixtures = crate::support::scratch::root().join("tests/fixtures/gzip");
    fs::create_dir_all(scratch.0.join("registry/dl")).unwrap();
    for archive in ["cfg-if-1.0.4.crate", "tiny-0.1.0.crate"] {
        fs::copy(fixtures.join(archive), scratch.0.join("registry/dl").join(archive)).unwrap();
    }
    let repository = |name: &str| {
        let dir = scratch.0.join(name);
        scratch.write(
            &format!("{name}/Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        );
        scratch.write(&format!("{name}/src/lib.rs"), "");
        git::run(&dir, &["init", "-q"]);
        git::run(&dir, &["add", "-A"]);
        git::run(&dir, &["commit", "-q", "-m", "one"]);
        (git::file_url(&dir), git::run(&dir, &["rev-parse", "HEAD"]))
    };
    let ((gita, a), (gitb, b)) = (repository("gita"), repository("gitb"));
    // The registry `corp` locks the archive of cfg-if too, and so names the same tree.
    scratch.write(
        "registry/corp/config.json",
        &format!("{{\"dl\":\"{url}/corp-dl/{{crate}}-{{version}}.crate\"}}"),
    );
    scratch.write("registry/corp/cf/g-/cfg-if", CFG_IF);
    scratch.root(
        &["util", "app"],
        &format!("\n[registries]\ncorp = {{ index = \"{url}/corp\" }}\n"),
    );
    scratch.write(
        "app/subrosa.toml",
        &format!(
            "[package]\nname = \"app\"\n\n[deps]\nutil = true\ncfg-if = \"1\"\ntiny = \"0.1\"\n\
             corp-cfg-if = {{ package = \"cfg-if\", registry = \"corp\", version = \"1\" }}\n\
             gita = {{ git = \"{gita}\", branch = \"main\" }}\ngitb = {{ git = \"{gitb}\", branch = \"main\" }}\n"
        ),
    );
    // The domain `tools` locks `cfg-if 1.0.4` and `tiny 0.1.0` as the default domain does.
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    let domains = "members = [\"util\", \"app\", \"tools\"]\n\n[domains.tools]\nmembers = [\"tools\"]\n";
    scratch.write(
        "subrosa.toml",
        &root.replace("members = [\"util\", \"app\"]\n", domains),
    );
    scratch.write(
        "tools/subrosa.toml",
        "[package]\nname = \"tools\"\n\n[deps]\ncfg-if = \"1\"\ntiny = \"0.1\"\n",
    );
    let index = format!("index={url}");
    let locked = scratch.sr(&["lock", "--set", &index]);
    assert_eq!(locked.status.code(), Some(0));
    let lock = fs::read(scratch.0.join("subrosa.lock")).unwrap();
    // A new machine: the store holds no tree, no note, and no check of the bytes of the lock.
    drop(subrosa::sys::fs::remove_protected(&scratch.0.join("store")));
    origin::taken(&log);
    let fetched = scratch.sr(&["fetch", "--locked", "--set", &index]);
    assert_eq!(
        (fetched.status.code(), summary(&fetched)),
        (
            Some(0),
            "Finished fetch · 2 locks, 5 sources, 0 toolchain components\n".to_owned()
        ),
        "{}",
        String::from_utf8_lossy(&fetched.stderr)
    );
    assert_eq!(
        origin::taken(&log),
        [
            "/config.json 200",
            "/dl/cfg-if-1.0.4.crate 200",
            "/dl/tiny-0.1.0.crate 200"
        ]
    );
    let trees = [
        "cfg-if-1.0.4-9330f8b2ff13f34540b44e946ef35111".to_owned(),
        "tiny-0.1.0-8060b029cf72d5c25f6c9b156761f084".to_owned(),
        format!("git-{}", a.get(..32).unwrap()),
        format!("git-{}", b.get(..32).unwrap()),
    ];
    for tree in trees {
        let manifest = scratch.0.join("store/src-v1").join(tree).join("Cargo.toml");
        assert!(manifest.is_file(), "{}", manifest.display());
    }
    assert!(fs::read(scratch.0.join("subrosa.lock")).unwrap() == lock);
}

/// A locked fetch reads Cargo's sparse crates.io archive through the lock checksum.
/// A changed archive or one over 1 GiB cannot publish a tree. A replacement index must supply its own archive.
/// An unusable cache directory still permits the online request to crates.io. A local proxy records that request.
/// An offline fetch reports the native cache-open error when the host distinguishes it from a missing file.
/// The source digest comes from the vendored cfg-if archive, extracted with tar and hashed with sha256sum.
#[test]
fn a_locked_fetch_reuses_only_the_verified_crates_io_archive() {
    let scratch = Scratch::new("cargo-archives");
    scratch.write("registry/config.json", r#"{"dl":"crates/{crate}-{version}.crate"}"#);
    scratch.write("registry/cf/g-/cfg-if", CFG_IF);
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\ncfg-if = \"1\"\n",
    );
    let index = format!("index={}", scratch.0.join("registry").display());
    let locked = scratch.sr(&["lock", "--offline", "--set", &index]);
    assert_eq!(locked.status.code(), Some(0));
    let home = scratch.0.join("cargo");
    let cache = home.join("registry/cache/index.crates.io-1949cf8c6b5b557f");
    fs::create_dir_all(&cache).unwrap();
    let file = cache.join("cfg-if-1.0.4.crate");
    let bytes = include_bytes!("../fixtures/gzip/cfg-if-1.0.4.crate");
    fs::write(&file, bytes).unwrap();
    let fetch = |store: &str, origin: &str| {
        let store = format!("store={}", scratch.0.join(store).display());
        scratch
            .command(&["fetch", "--locked", "--offline", "--set", &store, "--set", origin])
            .env("CARGO_HOME", &home)
            .output()
            .unwrap()
    };
    let public = "index=https://index.crates.io";
    let tree = "src-v1/cfg-if-1.0.4-9330f8b2ff13f34540b44e946ef35111";
    let good = fetch("verified", public);
    assert_eq!(good.status.code(), Some(0), "{}", String::from_utf8_lossy(&good.stderr));
    let source = fs::read(scratch.0.join("verified").join(tree).join("src/lib.rs")).unwrap();
    assert_eq!(
        subrosa::digest::Sha256::of(&source).to_string(),
        "sha256:c09723e0890d15810374009e96b20bf0eb2f65f383006516f34db36240835c85"
    );

    let replacement = fetch("replacement", "index=http://127.0.0.1:1");
    assert_eq!(replacement.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&replacement.stderr)
            .starts_with("error[SR7007]: the source of `cfg-if 1.0.4` is not in the store, and subrosa runs offline")
    );
    let changed = [&bytes[..], b"\0"].concat();
    fs::write(&file, &changed).unwrap();
    let refused = fetch("corrupt", public);
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refused.stderr).starts_with(
        "error[SR4008]: the archive of `cfg-if 1.0.4` is refused: the archive has the checksum \
         sha256:00265660d20046871d3d1856b0aeafbe1545807b5b5748120cbdb2ec188568bf"
    ));
    assert!(!scratch.0.join("corrupt").join(tree).exists());
    assert_eq!(fs::read(&file).unwrap(), changed);

    fs::File::create(&file).unwrap().set_len((1 << 30) + 1).unwrap();
    let oversized = fetch("oversized", public);
    assert_eq!(oversized.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&oversized.stderr).starts_with(
        "error[SR4008]: the archive of `cfg-if 1.0.4` is refused: the compressed archive holds 1073741825 bytes, \
         more than its opening length or 1 GiB"
    ));
    assert!(!scratch.0.join("oversized").join(tree).exists());

    fs::remove_dir_all(&cache).unwrap();
    fs::write(&cache, b"file").unwrap();
    let cause = fs::File::open(&file).unwrap_err();
    let offline = fetch("unmapped-offline", public);
    let (code, reason) = if cause.kind() == std::io::ErrorKind::NotFound {
        ("error[SR7007]", "`cfg-if 1.0.4` is not in the store".to_owned())
    } else {
        ("error[SR4008]", cause.to_string())
    };
    let stderr = String::from_utf8_lossy(&offline.stderr);
    assert_eq!(offline.status.code(), Some(1));
    assert!(stderr.contains(code) && stderr.contains(&reason), "{stderr}");

    let (proxy, requests) = origin::origin(|_| (403, vec![], vec![]));
    let online = scratch
        .command(&["fetch", "--locked", "--set", public, "--set", "store=unmapped-store"])
        .env("CARGO_HOME", &home)
        .env("HTTPS_PROXY", proxy)
        .output()
        .unwrap();
    assert_eq!(origin::taken(&requests), ["CONNECT index.crates.io:443 403"]);
    assert_eq!(online.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&online.stderr);
    assert!(
        stderr.contains("error[SR7004]: cannot fetch `https://index.crates.io/config.json`"),
        "{stderr}"
    );
}

/// Contract: a Cargo project builds with no request when Cargo holds its index files and its archives, because
/// `Cargo.lock` names each version. A requirement that no locked version meets needs a current index file. So does a
/// build while a Cargo holds its lock, because it writes these files in place. Catches a request for each index file, an
/// old version in place of a new one, and a read of half a file. Oracle: the format that Cargo writes, and the log of a
/// proxy that refuses each request.
#[test]
fn a_cargo_project_builds_from_the_index_files_that_cargo_holds() {
    let scratch = Scratch::new("cargo-index");
    let (home, public) = (scratch.0.join("cargo"), "index.crates.io-1949cf8c6b5b557f");
    let kept = format!("\x03\x02\0\0\0etag: \"a1\"\x001.0.4\0{}\0", CFG_IF.trim_end());
    scratch.write(&format!("cargo/registry/index/{public}/.cache/cf/g-/cfg-if"), &kept);
    scratch.write("cargo/.package-cache", "");
    let archives = home.join("registry/cache").join(public);
    fs::create_dir_all(&archives).unwrap();
    fs::write(archives.join("cfg-if-1.0.4.crate"), CFG_IF_ARCHIVE).unwrap();
    let (proxy, requests) = origin::origin(|_| (403, vec![], vec![]));
    let checksum = "9330f8b2ff13f34540b44e946ef35111825727b38d33286ef986142615121801";
    let build = |case: &str, version: &str| {
        let package = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
        scratch.write(
            &format!("{case}/Cargo.toml"),
            &format!("{package}\n[dependencies]\ncfg-if = \"{version}\"\n"),
        );
        scratch.write(
            &format!("{case}/Cargo.lock"),
            &format!(
                "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"cfg-if\",\n]\n\n\
                 [[package]]\nname = \"cfg-if\"\nversion = \"1.0.4\"\n\
                 source = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"{checksum}\"\n"
            ),
        );
        scratch.write(
            &format!("{case}/src/main.rs"),
            "fn main() { cfg_if::cfg_if! { if #[cfg(all())] {} } }\n",
        );
        let store = format!("store={}", scratch.0.join(case).join("store").display());
        let compiler = format!("toolchains.stable={}", pinned::sysroot());
        let output = scratch
            .command(&["build"])
            .args(
                ["index=https://index.crates.io", &store, &compiler]
                    .map(|key| ["--set", key])
                    .concat(),
            )
            .current_dir(scratch.0.join(case))
            .env("CARGO_HOME", &home)
            .env("HTTPS_PROXY", &proxy)
            .output()
            .unwrap();
        eprintln!("{}", String::from_utf8_lossy(&output.stderr));
        (output.status.code(), origin::taken(&requests))
    };
    assert_eq!(build("held", "1"), (Some(0), vec![]));
    let refused = (Some(1), vec!["CONNECT index.crates.io:443 403".to_owned()]);
    assert_eq!(build("newer", "1.0.5"), refused);
    let cargo = fs::File::open(home.join(".package-cache")).unwrap();
    cargo.lock().unwrap();
    assert_eq!(build("busy", "1"), refused);
}

/// Contract: `$CARGO metadata` of a build script includes each package that Cargo locks. One is for another platform. An
/// enabled feature names the other one only as `dep?/feature`, so no native lock holds it. A cold build acquires their
/// sources. After `sr fetch`, a build sends no request for them.
/// The build script exits successfully on a missing package, so the compiler also checks the metadata answer.
/// Oracle: the two packages of the fixtures, the log of the origin, and the help of SR7007.
#[test]
fn cargo_metadata_has_each_package_that_cargo_locks() {
    let scratch = Scratch::new("metadata-packages");
    let served = scratch.0.join("registry");
    let (url, log) = origin::origin(
        move |asked| match fs::read(served.join(asked.path.trim_start_matches('/'))) {
            Ok(bytes) => (200, Vec::new(), bytes),
            Err(_) => (404, Vec::new(), Vec::new()),
        },
    );
    scratch.write(
        "twig/subrosa.toml",
        "[package]\nname = \"twig\"\nversion = \"1.0.0\"\nlicense = \"MIT\"\ndescription = \"A twig.\"\n\
         publish = [\"crates-io\"]\n\n[features]\nstd = []\n",
    );
    scratch.write("twig/src/lib.rs", "");
    scratch.root(&["twig"], "");
    let packaged = scratch.sr(&["package", "--no-verify", "--offline"]);
    assert_eq!(packaged.status.code(), Some(0));
    let twig = fs::read(scratch.0.join("target/package/twig-1.0.0.crate")).unwrap();
    scratch.root(&["util", "app"], "");
    let checksum = subrosa::digest::Sha256::of(&twig).hex();
    scratch.write(
        "registry/config.json",
        &format!("{{\"dl\":\"{url}/{{crate}}-{{version}}.crate\"}}"),
    );
    scratch.write("registry/cf/g-/cfg-if", CFG_IF);
    scratch.write(
        "registry/tw/ig/twig",
        &format!(
            r#"{{"name":"twig","vers":"1.0.0","deps":[],"cksum":"{}","features":{{"std":[]}},"yanked":false,"pubtime":"2026-01-01T00:00:00Z"}}"#,
            checksum.digits(64),
        ),
    );
    fs::write(scratch.0.join("registry/cfg-if-1.0.4.crate"), CFG_IF_ARCHIVE).unwrap();
    fs::write(scratch.0.join("registry/twig-1.0.0.crate"), twig).unwrap();
    scratch.write(
        "vendor/leaf/Cargo.toml",
        "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n\
         [dependencies]\ntwig = { version = \"1\", optional = true }\n\n[features]\ndefault = [\"twig?/std\"]\n",
    );
    scratch.write("vendor/leaf/src/lib.rs", "");
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nleaf = { path = \"../vendor/leaf\" }\n\
         cfg-if = { version = \"1\", when = 'cfg(target_os = \"none\")' }\n",
    );
    scratch.write(
        "app/build.rs",
        r##"fn main() {
    let result = std::process::Command::new(std::env::var_os("CARGO").unwrap())
        .args(["metadata", "--format-version=1"]).output().unwrap();
    let text = String::from_utf8(result.stdout).unwrap();
    let packages = [r#"{"name":"cfg-if","version":"1.0.4","#, r#"{"name":"twig","version":"1.0.0","#];
    println!("cargo:rustc-env=FOUND={}", packages.iter().all(|package| text.contains(package)));
}"##,
    );
    scratch.write("app/src/main.rs", r#"fn main() { println!("{}", env!("FOUND")); }"#);
    let run = |args: &[&str]| {
        let output = scratch.sr(&[args, &["--set", &format!("index={url}")]].concat());
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let found = || {
        let ran = Command::new(scratch.0.join("target/debug/app")).output().unwrap();
        String::from_utf8(ran.stdout).unwrap()
    };
    run(&["build"]);
    assert_eq!(found().trim_end(), "true");
    drop(subrosa::sys::fs::remove_protected(&scratch.0.join("store")));
    run(&["fetch"]);
    origin::taken(&log);
    run(&["build", "--offline"]);
    assert_eq!((found().trim_end(), origin::taken(&log)), ("true", Vec::new()));
}

/// Contract: an index in a directory names the archive of each version by the `dl` of its
/// `config.json`. Relative `dl` names a local file read through the download archive path and checked against the
/// lock. Empty-store cold builds need no network. A `dl` that is a URL downloads, as for an index at a URL, and offline
/// it is SR7007 with no request. An archive of other bytes is SR4008, and one that the directory lacks is SR4001, which
/// names its path. A directory in the place of the archive is SR4008. Catches directory indexes without archives,
/// relative `dl` resolved from the working directory, unchecked files, and URL templates treated as paths. Catches an
/// unreadable archive reported as absent or as exhausted input, and an offline download. Oracle: cfg-if 1.0.4 archive
/// and crates.io index line, origin log, and hand-counted build summaries for `cfg-if`, `util`, and `app`.
#[test]
fn an_index_in_a_directory_names_its_archives() {
    let scratch = Scratch::new("index-dir");
    let registry = scratch.0.join("registry");
    scratch.write("registry/config.json", "{\"dl\":\"crates/{crate}-{version}.crate\"}");
    scratch.write("registry/cf/g-/cfg-if", CFG_IF);
    let file = registry.join("crates").join("cfg-if-1.0.4.crate");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, CFG_IF_ARCHIVE).unwrap();
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nutil = true\ncfg-if = \"1\"\n",
    );
    let index = format!("index={}", registry.display());
    let tree = scratch
        .0
        .join("store/src-v1/cfg-if-1.0.4-9330f8b2ff13f34540b44e946ef35111");
    let built = scratch.sr(&["build", "--offline", "--set", &index]);
    assert_eq!(
        (built.status.code(), summary(&built)),
        (
            Some(0),
            "Locked subrosa.lock: added cfg-if 1 1.0.4\nprofile=dev · 3 compiled, 0 reused\n".to_owned()
        ),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    assert!(tree.join("Cargo.toml").is_file());
    // Each later build reads the archive again into an empty store.
    let fresh = |index: &str| {
        drop(subrosa::sys::fs::remove_protected(&tree));
        fs::remove_dir_all(scratch.0.join("store/state")).unwrap();
        let output = scratch.sr(&["build", "--set", index]);
        let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
        (output.status.code(), stderr)
    };
    fs::write(&file, [CFG_IF_ARCHIVE, b"\0"].concat()).unwrap();
    let (code, stderr) = fresh(&index);
    let refused = "error[SR4008]: the archive of `cfg-if 1.0.4` is refused: the archive has the checksum";
    let read = format!("subrosa read it from `{}`, and published no tree of it", file.display());
    assert_eq!(
        (code, stderr.starts_with(refused), stderr.contains(&read)),
        (Some(1), true, true),
        "{stderr}"
    );
    fs::remove_file(&file).unwrap();
    let (code, stderr) = fresh(&index);
    let missing = format!(
        "error[SR4001]: the source of `cfg-if 1.0.4` is not in the store\n  = note: subrosa reads it from `{}`, which does \
         not exist\n",
        file.display()
    );
    assert_eq!((code, stderr.starts_with(&missing)), (Some(1), true), "{stderr}");
    // A directory in the place of the archive exists, and it does not read.
    fs::create_dir(&file).unwrap();
    let (code, stderr) = fresh(&index);
    let unread = "error[SR4008]: the archive of `cfg-if 1.0.4` is refused: ";
    assert_eq!(
        (code, stderr.starts_with(unread), stderr.contains(&read)),
        (Some(1), true, true),
        "{stderr}"
    );
    fs::remove_dir(&file).unwrap();
    let (url, log) = origin::origin(|asked| match asked.path.as_str() {
        "/dl/cfg-if-1.0.4.crate" => (200, Vec::new(), CFG_IF_ARCHIVE.to_vec()),
        _ => (404, Vec::new(), Vec::new()),
    });
    scratch.write(
        "registry/config.json",
        &format!("{{\"dl\":\"{url}/dl/{{crate}}-{{version}}.crate\"}}"),
    );
    let (code, stderr) = fresh(&index);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(origin::taken(&log), ["/dl/cfg-if-1.0.4.crate 200"]);
    // Offline, an archive at a URL is SR7007, with no request.
    drop(subrosa::sys::fs::remove_protected(&tree));
    fs::remove_dir_all(scratch.0.join("store/state")).unwrap();
    let offline = scratch.sr(&["build", "--offline", "--set", &index]);
    let stderr = String::from_utf8_lossy(&offline.stderr).replace("\r\n", "\n");
    let unreached = "error[SR7007]: the source of `cfg-if 1.0.4` is not in the store, and subrosa runs offline\n";
    assert_eq!(
        (offline.status.code(), stderr.starts_with(unreached)),
        (Some(1), true),
        "{stderr}"
    );
    assert_eq!(origin::taken(&log), Vec::<String>::new());
}

/// Contract: pending source acquisitions hold no file. A cold fetch fits 256 child descriptors.
/// Catches one open archive lock for each queued source. Oracle: 512 registries serve distinct gzip headers of tiny.
/// Each header has its own SHA-256. The workspace has one lock. Each complete tree contains the fixture's literal manifest.
#[cfg(unix)]
#[test]
fn a_cold_fetch_fits_the_child_file_limit() {
    let scratch = Scratch::new("fetch-files");
    let served = scratch.0.join("registry");
    let (url, _) = origin::origin(
        move |asked| match fs::read(served.join(asked.path.trim_start_matches('/'))) {
            Ok(bytes) => (200, Vec::new(), bytes),
            Err(_) => (404, Vec::new(), Vec::new()),
        },
    );
    let fixture = crate::support::scratch::root().join("tests/fixtures/gzip/tiny-0.1.0.crate");
    let mut archive = fs::read(fixture).unwrap();
    assert_eq!(&archive[..10], &[31, 139, 8, 0, 0, 0, 0, 0, 2, 255]);
    let mut root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    root.push_str("\n[registries]\n");
    let mut app = "[package]\nname = \"app\"\n\n[deps]\nutil = true\n".to_owned();
    let mut expected = Vec::new();
    for index in 0..512u32 {
        archive[4..8].copy_from_slice(&(index + 1).to_le_bytes());
        let hash = subrosa::digest::Sha256::of(&archive).hex();
        let checksum = hash.digits(64);
        let name = format!("r{index}");
        writeln!(root, "{name} = {{ index = \"{url}/{name}\" }}").unwrap();
        writeln!(
            app,
            "{name} = {{ package = \"tiny\", registry = \"{name}\", version = \"=0.1.0\" }}"
        )
        .unwrap();
        scratch.write(
            &format!("registry/{name}/config.json"),
            &format!("{{\"dl\":\"{url}/{name}/{{crate}}-{{version}}.crate\"}}"),
        );
        scratch.write(
            &format!("registry/{name}/ti/ny/tiny"),
            &format!(
                "{{\"name\":\"tiny\",\"vers\":\"0.1.0\",\"deps\":[],\"cksum\":\"{checksum}\",\"features\":{{}},\"yanked\":false}}\n"
            ),
        );
        fs::write(scratch.0.join(format!("registry/{name}/tiny-0.1.0.crate")), &archive).unwrap();
        expected.push(format!("tiny-0.1.0-{}", hash.digits(32)));
    }
    scratch.write("subrosa.toml", &root);
    scratch.write("app/subrosa.toml", &app);
    let fetched = scratch.limited(&["fetch", "--format", "json"], 256);
    assert_eq!(
        fetched.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&fetched.stdout)
    );
    let stdout = String::from_utf8(fetched.stdout).unwrap();
    let records: Vec<&str> = stdout
        .lines()
        .filter(|line| line.starts_with(r#"{"type":"fetch","#))
        .collect();
    assert_eq!(records, [r#"{"type":"fetch","locks":1,"sources":512,"components":0}"#]);
    let sources = scratch.0.join("store/src-v1");
    let mut actual: Vec<String> = fs::read_dir(&sources)
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().unwrap().is_dir())
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect();
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected);
    for name in actual {
        assert_eq!(
            fs::read(sources.join(name).join("Cargo.toml")).unwrap(),
            b"[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"
        );
    }
}

/// Contract: `sr vendor` writes every locked registry source in fixture-registry layout. Includes
/// `config.json` with relative `dl`, index files containing only locked versions, and archives matching locked
/// SHA-256 values. A registry of `[registries]` keeps the same layout in `registries/<name>/`. Adds a root `[vendor]`
/// table if absent, after a newline that ends the last line. Every machine then builds from that directory, offline
/// with an empty store, without requests or
/// setup steps. A second `sr vendor` fetches nothing. `[toolchain] targets` limits locked and vendored packages to
/// those targets. `sr vendor` removes files unused by all locks, and the layout of each registry that no lock names. A
/// directory that lacks an archive is SR4001, which names it. A directory with other files is SR4009, which removes
/// nothing, and so is a file in the place of the directory, with no request. Catches unreadable layouts, indexes
/// containing every published version, and configured registries using crates.io layout. Catches directory-backed
/// builds downloading, repeated fetches, stale retained files and layouts, and missing-archive errors without help.
/// Also catches vendor operations deleting user files, a vendor file taken for an empty directory, and a table joined
/// to a last line that has no newline. Oracle: cfg-if 1.0.4 archive and crates.io index line, the sparse index layout,
/// origin log, and hand-counted summaries.
#[test]
fn sr_vendor_writes_the_sources_that_each_build_reads() {
    let scratch = Scratch::new("vendor");
    let served = scratch.0.join("registry");
    let (url, log) = origin::origin(
        move |asked| match fs::read(served.join(asked.path.trim_start_matches('/'))) {
            Ok(bytes) => (200, Vec::new(), bytes),
            Err(_) => (404, Vec::new(), Vec::new()),
        },
    );
    // `zzz` of crates.io applies on no target of the host. Its archive has the bytes that its line names.
    let zzz = CFG_IF.replace("cfg-if", "zzz").replace("1.0.4", "1.0.0");
    let older = CFG_IF.replace("1.0.4", "1.0.3");
    scratch.write(
        "registry/config.json",
        &format!("{{\"dl\":\"{url}/dl/{{crate}}-{{version}}.crate\"}}"),
    );
    scratch.write("registry/3/z/zzz", &zzz);
    scratch.write(
        "registry/corp/config.json",
        &format!("{{\"dl\":\"{url}/corp-dl/{{crate}}-{{version}}.crate\"}}"),
    );
    scratch.write("registry/corp/cf/g-/cfg-if", &format!("{older}{CFG_IF}"));
    for file in ["dl/zzz-1.0.0.crate", "corp-dl/cfg-if-1.0.4.crate"] {
        let path = scratch.0.join("registry").join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, CFG_IF_ARCHIVE).unwrap();
    }
    let pin = pinned::channel();
    let root = |targets: &str| {
        format!(
            "[workspace]\nmembers = [\"util\", \"app\"]\n\n[toolchain]\nchannel = \"{pin}\"\n{targets}\n\
             [registries]\ncorp = {{ index = \"{url}/corp\" }}\n"
        )
    };
    scratch.write("subrosa.toml", root("").trim_end());
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nutil = true\ncfg-if = { registry = \"corp\", version = \"1\" }\n\
         zzz = { version = \"1\", when = \"cfg(target_os = \\\"none\\\")\" }\n",
    );
    let index = format!("index={url}");
    let vendor = || {
        let output = scratch.sr(&["vendor", "--set", &index]);
        let summary = summary(&output);
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            summary,
        )
    };
    let read = |path: &str| fs::read(scratch.0.join(path)).unwrap();
    let (code, stdout, summary) = vendor();
    assert_eq!(
        (code, stdout.as_str(), summary.as_str()),
        (
            Some(0),
            "subrosa.toml: added [vendor] dir = \"vendor\"\n",
            "Locked subrosa.lock: added cfg-if 1 (registry corp) 1.0.4\nLocked subrosa.lock: added zzz 1 1.0.0\n\
             Finished vendor · 1 lock, 2 sources, 4 fetched\n"
        )
    );
    let text = |path: &str| String::from_utf8(read(path)).unwrap();
    assert_eq!(
        text("subrosa.toml"),
        format!("{}\n[vendor]\ndir = \"vendor\"\n", root(""))
    );
    let config = "{\"dl\":\"crates/{crate}-{version}.crate\"}\n";
    assert_eq!(text("vendor/config.json"), config);
    assert_eq!(text("vendor/3/z/zzz"), zzz);
    assert!(read("vendor/crates/zzz-1.0.0.crate") == CFG_IF_ARCHIVE);
    assert_eq!(text("vendor/registries/corp/config.json"), config);
    assert_eq!(text("vendor/registries/corp/cf/g-/cfg-if"), CFG_IF);
    assert!(read("vendor/registries/corp/crates/cfg-if-1.0.4.crate") == CFG_IF_ARCHIVE);
    // A new machine builds from the directory alone.
    drop(subrosa::sys::fs::remove_protected(&scratch.0.join("store")));
    origin::taken(&log);
    let built = scratch.sr(&["build", "--offline", "--set", &index]);
    assert_eq!(
        (built.status.code(), self::summary(&built)),
        (Some(0), "profile=dev · 3 compiled, 0 reused\n".to_owned()),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    assert_eq!(origin::taken(&log), Vec::<String>::new());
    let (code, stdout, summary) = vendor();
    assert_eq!(
        (code, stdout.as_str(), summary.as_str()),
        (Some(0), "", "Finished vendor · 1 lock, 2 sources, 0 fetched\n")
    );
    assert_eq!(origin::taken(&log), Vec::<String>::new());
    // The declared targets of the host leave `zzz` out of the lock, so its files go. So does the layout of a registry
    // that no lock names.
    scratch.write("vendor/registries/gone/config.json", config);
    let host = super::support::host();
    let declared = format!("targets = [\"{host}\"]\n");
    scratch.write(
        "subrosa.toml",
        &format!("{}\n[vendor]\ndir = \"vendor\"\n", root(&declared)),
    );
    let (code, _, summary) = vendor();
    assert_eq!(
        (code, summary.as_str()),
        (
            Some(0),
            "Locked subrosa.lock: removed zzz 1 1.0.0\nFinished vendor · 1 lock, 1 source, 0 fetched\n"
        )
    );
    for gone in ["vendor/3", "vendor/crates", "vendor/registries/gone"] {
        assert!(!scratch.0.join(gone).exists(), "{gone}");
    }
    // A directory that lacks an archive names it, below the real path of the root, with no `\\?\` before the drive on
    // Windows.
    let real = fs::canonicalize(&scratch.0).unwrap().display().to_string();
    let real = PathBuf::from(real.strip_prefix(r"\\?\").unwrap_or(&real));
    let lacked = ["vendor", "registries", "corp", "crates", "cfg-if-1.0.4.crate"];
    let lacked = lacked.iter().fold(real.clone(), |path, part| path.join(part));
    fs::remove_file(&lacked).unwrap();
    drop(subrosa::sys::fs::remove_protected(&scratch.0.join("store")));
    let short = scratch.sr(&["build", "--offline", "--set", &index]);
    let stderr = String::from_utf8_lossy(&short.stderr).replace("\r\n", "\n");
    let missing = format!(
        "error[SR4001]: the source of `cfg-if 1.0.4` is not in the store\n  = note: subrosa reads it from `{}`, which does \
         not exist\n  = help: run `sr vendor` to write the source of each package of each lock\n",
        lacked.display()
    );
    assert_eq!(
        (short.status.code(), stderr.starts_with(&missing)),
        (Some(1), true),
        "{stderr}"
    );
    // A directory with a file that no vendor directory holds stays as it is.
    scratch.write("other/notes.txt", "mine\n");
    scratch.write(
        "subrosa.toml",
        &format!("{}\n[vendor]\ndir = \"other\"\n", root(&declared)),
    );
    let output = scratch.sr(&["vendor", "--set", &index]);
    let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
    let refused = format!(
        "error[SR4009]: cannot write the vendor directory `{}`: it holds `notes.txt`, which `sr vendor` does not \
         write\n",
        real.join("other").display()
    );
    assert_eq!(
        (output.status.code(), stderr.starts_with(&refused)),
        (Some(1), true),
        "{stderr}"
    );
    assert_eq!(text("other/notes.txt"), "mine\n");
    // A vendor directory that is a file is SR4009, which names it, with no request.
    scratch.write("plain", "mine\n");
    scratch.write(
        "subrosa.toml",
        &format!("{}\n[vendor]\ndir = \"plain\"\n", root(&declared)),
    );
    origin::taken(&log);
    let output = scratch.sr(&["vendor", "--set", &index]);
    let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
    let refused = format!(
        "error[SR4009]: cannot write the vendor directory `{}`: ",
        real.join("plain").display()
    );
    assert_eq!(
        (output.status.code(), stderr.starts_with(&refused)),
        (Some(1), true),
        "{stderr}"
    );
    assert_eq!((text("plain"), origin::taken(&log)), ("mine\n".to_owned(), Vec::new()));
}

/// A cold plan retains both branches' features when their Git trees arrive separately.
/// A plan with all sources present must give identical causes, unit IDs, and compiler arguments.
/// The fixture declares the features `left`, `right`, and `shared`. Both acquisition orders must keep them.
#[test]
fn cold_and_prefetched_diamonds_give_the_same_feature_plan() {
    let scratch = Scratch::new("feature-diamond");
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let repository = |name: &str, tables: &str| {
        let dir = scratch.0.join(name);
        scratch.write(
            &format!("{name}/Cargo.toml"),
            &format!("[package]\nname='{name}'\nversion='1.0.0'\nedition='2021'\n{tables}"),
        );
        scratch.write(&format!("{name}/src/lib.rs"), "");
        git::run(&dir, &["init", "-q"]);
        git::run(&dir, &["add", "-A"]);
        git::run(&dir, &["commit", "-q", "-m", "fixture"]);
        git::file_url(&dir)
    };
    let leaf = repository("leaf", "[features]\nleft=[]\nright=[]\nshared=[]\n");
    let mut manifest = format!(
        "[package]\nname='root'\n[toolchain]\nchannel='{}'\n[deps]\n",
        pinned::channel()
    );
    for name in ["left", "right"] {
        let url = repository(
            name,
            &format!("[dependencies]\nleaf={{git='{leaf}', branch='main', features=['{name}', 'shared']}}\n"),
        );
        writeln!(manifest, "{name}={{git='{url}', branch='main'}}").unwrap();
    }
    scratch.write("ws/subrosa.toml", &manifest);
    scratch.write("ws/src/lib.rs", "");
    let sr = |store: &str, args: &[&str]| {
        let output = scratch
            .command(&["--set", &format!("store={}", scratch.0.join(store).display())])
            .args(args)
            .current_dir(scratch.0.join("ws"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    };
    sr("seed", &["lock"]);
    sr("warm", &["fetch", "--locked"]);
    let plan = |store| {
        let stdout = sr(store, &["build", "--locked", "--plan", "--format", "json"]);
        stdout
            .lines()
            .filter(|line| line.starts_with(r#"{"type":"unit","#) || line.starts_with(r#"{"type":"action","#))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let cold = plan("cold");
    let leaf = super::records(&cold, "unit")
        .into_iter()
        .map(super::json::Json::parse)
        .find(|unit| unit.get("package").text() == "leaf")
        .unwrap();
    let features: Vec<_> = leaf
        .get("features")
        .items()
        .iter()
        .map(|feature| feature.get("name").text())
        .collect();
    assert_eq!(features, ["left", "right", "shared"]);
    assert_eq!(cold, plan("warm"));
}

/// Contract: a cold build downloads only the trees that the domain sets of its scope read. Edges remain within their
/// node's scope. `mid` therefore uses build-scope feature sets, whose walk never reaches test dependency `cfg-if`. A
/// build of the tests of `app` then downloads the tree of `cfg-if`. A build without the default features compiles no
/// `cfg-if`, and still downloads its tree, because the domain set takes each member at its default. Catches
/// test-dependency downloads during builds. Catches domain walks failing to wait for downloads, causing SR4001. Oracle:
/// cfg-if 1.0.4 archive and crates.io index line, origin log, and hand-counted summaries. Builds compile `mid` and
/// `app`. Test builds compile `cfg-if` and `app`'s harness, reusing `mid`.
#[test]
fn a_cold_build_downloads_only_the_trees_that_the_domain_of_its_scope_reads() {
    let pin = pinned::channel();
    let mid = format!(
        "{{\"name\":\"mid\",\"vers\":\"1.0.0\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\"yanked\":false,\
         \"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
        "2".repeat(64)
    );
    // An `app` project with `deps`, a store containing `mid`'s tree, and an index origin serving the cfg-if archive.
    // Each build gives its summary and each download since the last.
    let project = |name: &str, deps: &str| {
        let scratch = Scratch::new(name);
        fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
        let served = scratch.0.join("registry");
        let (url, log) = origin::origin(
            move |asked| match fs::read(served.join(asked.path.trim_start_matches('/'))) {
                Ok(bytes) => (200, Vec::new(), bytes),
                Err(_) => (404, Vec::new(), Vec::new()),
            },
        );
        scratch.write(
            "registry/config.json",
            &format!("{{\"dl\":\"{url}/dl/{{crate}}-{{version}}.crate\"}}"),
        );
        scratch.write("registry/cf/g-/cfg-if", CFG_IF);
        scratch.write("registry/3/m/mid", &mid);
        fs::create_dir_all(scratch.0.join("registry/dl")).unwrap();
        fs::write(scratch.0.join("registry/dl/cfg-if-1.0.4.crate"), CFG_IF_ARCHIVE).unwrap();
        let tree = format!("store/src-v1/mid-1.0.0-{}", "2".repeat(32));
        scratch.write(
            &format!("{tree}/Cargo.toml"),
            "[package]\nname = \"mid\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
        );
        scratch.write(&format!("{tree}/src/lib.rs"), "pub const TEXT: &str = \"mid\";\n");
        scratch.write(
            "app/subrosa.toml",
            &format!("[package]\nname = \"app\"\n\n{deps}\n[toolchain]\nchannel = \"{pin}\"\n"),
        );
        scratch.write("app/src/main.rs", "fn main() {\n    println!(\"{}\", mid::TEXT);\n}\n");
        let build = move |scratch: &Scratch, args: &[&str]| {
            let index = format!("index={url}");
            let mut command = scratch.command(&[&["build", "--set", &index], args].concat());
            let built = command.current_dir(scratch.0.join("app")).output().unwrap();
            assert_eq!(
                built.status.code(),
                Some(0),
                "{}",
                String::from_utf8_lossy(&built.stderr)
            );
            let downloads: Vec<String> = (origin::taken(&log).into_iter())
                .filter(|line| line.starts_with("/dl/"))
                .collect();
            (summary(&built), downloads)
        };
        (scratch, build)
    };
    let locked = "Locked subrosa.lock: added cfg-if 1 1.0.4\nLocked subrosa.lock: added mid 1 1.0.0\n";
    let (scratch, build) = project("domain-tests", "[deps]\nmid = \"1\"\n\n[test-deps]\ncfg-if = \"1\"\n");
    assert_eq!(
        build(&scratch, &[]),
        (format!("{locked}profile=dev · 2 compiled, 0 reused\n"), Vec::new())
    );
    assert_eq!(
        build(&scratch, &["--kind", "test"]),
        (
            "profile=dev · 2 compiled, 1 reused\n".to_owned(),
            vec!["/dl/cfg-if-1.0.4.crate 200".to_owned()]
        )
    );
    let optional = "[deps]\nmid = \"1\"\ncfg-if = { version = \"1\", optional = true }\n\n\
                    [features]\ndefault = [\"dep:cfg-if\"]\n";
    let (scratch, build) = project("domain-defaults", optional);
    assert_eq!(
        build(&scratch, &["--no-default-features"]),
        (
            format!("{locked}profile=dev · 2 compiled, 0 reused\n"),
            vec!["/dl/cfg-if-1.0.4.crate 200".to_owned()]
        )
    );
}

/// A git dependency keeps its locked revision and inherits its workspace edition through a store path with `..`.
/// A cold build acquires the tree once. A warm build starts no Git. A fetch restores a missing tree.
/// A damaged manifest must return SR1001 without another acquisition. Check the program output and process trace.
#[test]
fn a_git_dependency_builds_from_the_tree_of_its_locked_revision() {
    let scratch = Scratch::new("git");
    let up = scratch.0.join("up");
    scratch.write(
        "up/Cargo.toml",
        "[package]\nname = \"gitdep\"\nversion = \"0.2.0\"\nedition = \"2021\"\n\n[dependencies]\ngitinner = { path = \"crates/inner\" }\n\
         [workspace]\nmembers = [\"crates/inner\"]\n[workspace.package]\nedition = \"2021\"\n",
    );
    scratch.write(
        "up/src/lib.rs",
        "pub fn word() -> &'static str {\n    gitinner::WORD\n}\n",
    );
    scratch.write(
        "up/crates/inner/Cargo.toml",
        "[package]\nname = \"gitinner\"\nversion = \"0.1.0\"\nedition.workspace = true\n",
    );
    scratch.write("up/crates/inner/src/lib.rs", "pub const WORD: &str = \"git\";\n");
    git::run(&up, &["init", "-q"]);
    git::run(&up, &["add", "-A"]);
    git::run(&up, &["commit", "-q", "-m", "one"]);
    let revision = git::run(&up, &["rev-parse", "HEAD"]);
    let url = git::file_url(&up);
    scratch.write(
        "app/subrosa.toml",
        &format!(
            "[package]\nname = \"app\"\n\n[deps]\nutil = true\ngitdep = {{ git = \"{url}\", branch = \"main\" }}\ngitinner = {{ git = \"{url}\", branch = \"main\" }}\n"
        ),
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{} {} {}\", util::greet(), gitdep::word(), gitinner::WORD.len());\n}\n",
    );
    let run = scratch.sr(&["run"]);
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "hi git 3\n",
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let lock = fs::read_to_string(scratch.0.join("subrosa.lock")).unwrap();
    let record = format!(
        "[package.\"gitdep 0.2 (git {url} branch main)\"]\nversion = \"0.2.0\"\nrevision = \"sha1:{revision}\"\ndeps = [\n \"gitinner\",\n]\n"
    );
    assert!(lock.contains(&record), "{lock}");
    // The resolved view gives the package of each git tree with the workspace above it, and the revision of its record.
    let view = scratch.sr(&["query", "--view", "resolved", "--format", "json"]);
    let view = String::from_utf8_lossy(&view.stdout);
    let top = format!("src-v1/git-{}", revision.get(..32).unwrap());
    for part in [
        &format!(r#""dir":"{top}/crates/inner""#),
        &format!(r#""tree":true,"workspace":"{top}""#),
        &format!(r#""revision":"sha1:{revision}""#),
    ] {
        assert!(view.contains(part), "{part}\n{view}");
    }
    drop(subrosa::sys::fs::remove_protected(&scratch.0.join("store")));
    git::run(&up, &["commit", "-q", "--allow-empty", "-m", "two"]);
    let trace = scratch.0.with_extension("trace.json");
    let cold = scratch.sr(&["--trace", trace.to_str().unwrap(), "build", "--locked"]);
    assert!(cold.status.success());
    assert_eq!(
        git::processes(&fs::read_to_string(&trace).unwrap()),
        5,
        "version probe, init, fetch, ls-tree, cat-file"
    );
    let store = scratch
        .0
        .join("store")
        .join(format!("src-v1/git-{}", revision.get(..32).unwrap()));
    assert!(store.join("src/lib.rs").is_file(), "the tree of the locked revision");
    let warm = scratch.sr(&["--trace", trace.to_str().unwrap(), "build"]);
    assert_eq!(summary(&warm), "profile=dev · 0 compiled, 4 reused\n");
    assert_eq!(
        git::processes(&fs::read_to_string(&trace).unwrap()),
        0,
        "a warm build starts no git"
    );
    let lock_file = scratch.0.join("subrosa.lock");
    let valid = fs::read_to_string(&lock_file).unwrap();
    let revision_line = format!("revision = \"sha1:{revision}\"\n");
    assert!(valid.contains(&revision_line));
    fs::write(&lock_file, valid.replace(&revision_line, "")).unwrap();
    let refused = scratch.sr(&["fetch", "--locked", "--offline"]);
    let error = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{error}");
    assert!(
        error.contains("SR6007") && error.contains("no valid `revision`"),
        "{error}"
    );
    fs::write(lock_file, valid).unwrap();
    // Store-checked locks replay without resolution. `sr fetch` restores missing revision trees, and later
    // builds need neither network nor git.
    let checked = scratch.sr(&["lock", "--locked"]);
    assert!(checked.status.success());
    drop(subrosa::sys::fs::remove_protected(&store));
    let alias = format!("store={}", scratch.0.join("app/../store").display());
    let fetched = scratch.sr(&["--set", &alias, "fetch", "--locked"]);
    assert_eq!(
        fetched.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&fetched.stderr)
    );
    assert!(store.join("src/lib.rs").is_file(), "the tree of the locked revision");
    let offline = scratch.sr(&["--trace", trace.to_str().unwrap(), "--offline", "build"]);
    assert_eq!(
        summary(&offline),
        "profile=dev · 0 compiled, 4 reused\n",
        "{}",
        String::from_utf8_lossy(&offline.stderr)
    );
    assert_eq!(
        git::processes(&fs::read_to_string(&trace).unwrap()),
        0,
        "an offline build after a fetch starts no git"
    );
    fs::remove_file(&trace).unwrap();
    let manifest = store.join("Cargo.toml");
    let mut permissions = fs::metadata(&manifest).unwrap().permissions();
    #[expect(clippy::permissions_set_readonly_false, reason = "the test damages the tree")]
    permissions.set_readonly(false);
    fs::set_permissions(&manifest, permissions).unwrap();
    fs::write(&manifest, "[").unwrap();
    let error = format!(
        "error[SR1001]: `src-v1/git-{}/Cargo.toml` is not valid TOML",
        revision.get(..32).unwrap()
    );
    for args in [&["--offline", "build"][..], &["--offline", "fetch"]] {
        let damaged = scratch.sr(args);
        let stderr = String::from_utf8_lossy(&damaged.stderr);
        assert_eq!(
            (damaged.status.code(), stderr.starts_with(&error)),
            (Some(1), true),
            "{args:?}: {stderr}"
        );
    }
}

/// A package of [`scripted`]: its name, its build script, and each other file with its text.
type Scripted<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

/// A git repository at `up` with one package of `Cargo.toml` and `build.rs` in `crates/<name>` for each of `packages`.
/// `README.md` and `shared/word.txt` are above the packages. Gives the URL of the repository and the name of the tree
/// of its commit in the store, `git-<revision>`.
fn scripted(scratch: &Scratch, packages: &[Scripted<'_>]) -> (String, String) {
    scratch.write("up/README.md", "top\n");
    scratch.write("up/shared/word.txt", "shared");
    for (name, script, files) in packages {
        let manifest =
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = \"build.rs\"\n");
        scratch.write(&format!("up/crates/{name}/Cargo.toml"), &manifest);
        scratch.write(&format!("up/crates/{name}/build.rs"), script);
        for (file, text) in *files {
            scratch.write(&format!("up/crates/{name}/{file}"), text);
        }
    }
    let up = scratch.0.join("up");
    git::run(&up, &["init", "-q"]);
    git::run(&up, &["add", "-A"]);
    git::run(&up, &["commit", "-q", "-m", "one"]);
    let revision = git::run(&up, &["rev-parse", "HEAD"]);
    (git::file_url(&up), format!("git-{}", revision.get(..32).unwrap()))
}

/// The count of the processes of build scripts in the trace at `trace`.
fn script_runs(trace: &Path) -> usize {
    let text = fs::read_to_string(trace).unwrap();
    (text.split("\"name\":\"").skip(1))
        .filter_map(|rest| rest.split_once('"'))
        .filter(|(name, after)| name.starts_with("build_script_build") && after.starts_with(",\"cat\":\"process\""))
        .count()
}

/// Contract (`wprcontrol` of zed): each run of a dependency build script goes on a private copy of its package in its
/// output directory, from its first run. So a script that writes below its package builds once, as with Cargo, and the
/// tree that each project shares keeps its commit, also for a user whom no mode stops. Each compile of a package that
/// its run changed reads the copy: by its directory, its source path, and `CARGO_MANIFEST_DIR`. A run that changed
/// nothing keeps a link to the package of the tree in place of its copy. The seal protects the copy, the tree digest of
/// the run holds it, `sr store verify` passes, and a warm build starts no process.
///
/// Catches a first run in the shared tree, a second run of a script that wrote, and a copy that a run that wrote nothing
/// keeps. Catches a compile that reads the tree of the store by its source path or by `CARGO_MANIFEST_DIR`, and a copy
/// that no tree digest holds. Oracle: the fixture by hand. `over` replaces the text of a committed file through
/// `CARGO_MANIFEST_DIR`. `adds` copies a new file, and `renames` renames a new file over a committed one. `quiet` writes
/// only into `OUT_DIR`.
///
/// The program prints the word of each. `over` gives its word twice, by its module and by `CARGO_MANIFEST_DIR`. It also
/// reads a file two levels above its package. Four packages give 12 actions, and `util` and `app` make 14. Each script
/// runs once.
#[test]
fn a_dependency_build_script_runs_once_on_a_private_copy_of_its_package() {
    let scratch = Scratch::new("script-writes");
    let word = |word: &str| format!("pub const WORD: &str = \"{word}\";\n");
    let over = format!(
        "fn main() {{\n    let dir = std::path::PathBuf::from(std::env::var_os(\"CARGO_MANIFEST_DIR\").unwrap());\n    \
         std::fs::write(dir.join(\"src/bindings.rs\"), {:?}).unwrap();\n}}\n",
        word("written")
    );
    let adds = "fn main() {\n    std::fs::copy(\"template.rs\", \"src/added.rs\").unwrap();\n}\n";
    let renames = format!(
        "fn main() {{\n    std::fs::write(\"src/bindings.rs.new\", {:?}).unwrap();\n    \
         std::fs::rename(\"src/bindings.rs.new\", \"src/bindings.rs\").unwrap();\n}}\n",
        word("renamed")
    );
    let quiet = format!(
        "fn main() {{\n    println!(\"cargo:rerun-if-changed=build.rs\");\n    \
         let out = std::path::PathBuf::from(std::env::var_os(\"OUT_DIR\").unwrap());\n    \
         std::fs::write(out.join(\"word.rs\"), {:?}).unwrap();\n}}\n",
        word("quiet")
    );
    let committed = word("committed");
    let module = "pub mod bindings;\n";
    let (url, tree) = scripted(
        &scratch,
        &[
            (
                "over",
                &over,
                &[
                    (
                        "src/lib.rs",
                        "pub mod bindings;\npub mod manifest {\n    \
                         include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/src/bindings.rs\"));\n}\n\
                         pub const SHARED: &str = include_str!(\"../../../shared/word.txt\");\n",
                    ),
                    ("src/bindings.rs", &committed),
                ],
            ),
            (
                "adds",
                adds,
                &[
                    (
                        "src/lib.rs",
                        "include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/src/added.rs\"));\n",
                    ),
                    ("template.rs", &word("added")),
                ],
            ),
            (
                "renames",
                &renames,
                &[("src/lib.rs", module), ("src/bindings.rs", &committed)],
            ),
            (
                "quiet",
                &quiet,
                &[("src/lib.rs", "include!(concat!(env!(\"OUT_DIR\"), \"/word.rs\"));\n")],
            ),
        ],
    );
    let dep = |name: &str| format!("{name} = {{ git = \"{url}\", branch = \"main\" }}\n");
    scratch.write(
        "app/subrosa.toml",
        &format!(
            "[package]\nname = \"app\"\n\n[deps]\nutil = true\n{}{}{}{}",
            dep("over"),
            dep("adds"),
            dep("renames"),
            dep("quiet")
        ),
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\n        \"{} {} {} {} {} {} {}\",\n        util::greet(),\n        \
         over::bindings::WORD,\n        over::manifest::WORD,\n        over::SHARED,\n        adds::WORD,\n        \
         renames::bindings::WORD,\n        quiet::WORD\n    );\n}\n",
    );
    let trace = scratch.0.with_extension("trace.json");
    let built = scratch.sr(&["--trace", trace.to_str().unwrap(), "build"]);
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert_eq!(built.status.code(), Some(0), "{stderr}");
    assert!(
        summary(&built).ends_with("profile=dev · 14 compiled, 0 reused\n"),
        "{stderr}"
    );
    assert_eq!(script_runs(&trace), 4, "each script runs once");
    let ran = Command::new(scratch.0.join("target/debug/app")).output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&ran.stdout),
        "hi written written shared added renamed quiet\n"
    );
    // The output directory of each run that wrote holds the copy of its package, which the seal protects. The copy of
    // another package holds a link to the package of the tree under the same name.
    let empty: Vec<&str> = Vec::new();
    assert_eq!(
        copies(&scratch, &tree),
        [empty, vec!["adds"], vec!["over"], vec!["renames"]]
    );
    let copy = |name: &str| {
        let mut copies = (scratch.outputs().into_iter())
            .map(|dir| dir.join("source").join(&tree).join("crates").join(name))
            .filter(|package| fs::symlink_metadata(package).is_ok_and(|metadata| metadata.is_dir()));
        let copy = copies.next().unwrap_or_else(|| panic!("no copy of `{name}`"));
        assert_eq!(copies.next(), None, "two copies of `{name}`");
        copy
    };
    let written = [
        ("over", "src/bindings.rs", word("written")),
        ("adds", "src/added.rs", word("added")),
        ("renames", "src/bindings.rs", word("renamed")),
    ];
    for (name, file, text) in &written {
        let file = copy(name).join(file);
        assert_eq!(fs::read_to_string(&file).unwrap(), *text, "{name}");
        assert!(fs::metadata(&file).unwrap().permissions().readonly(), "{name}");
    }
    let warm = scratch.sr(&["--trace", trace.to_str().unwrap(), "build"]);
    assert_eq!(summary(&warm), "profile=dev · 0 compiled, 14 reused\n");
    assert_eq!(script_runs(&trace), 0);
    fs::remove_file(&trace).unwrap();
    // The tree that each project shares keeps its commit, so it verifies.
    let shared = scratch.0.join("store/src-v1").join(&tree).join("crates");
    let held = |file: &str| fs::read_to_string(shared.join(file)).ok();
    let kept = ["over/src/bindings.rs", "adds/src/added.rs", "renames/src/bindings.rs"].map(held);
    assert_eq!(kept, [Some(committed.clone()), None, Some(committed)]);
    let verified = scratch.sr(&["store", "verify", "--format", "json"]);
    let stdout = String::from_utf8_lossy(&verified.stdout);
    assert_eq!(verified.status.code(), Some(0), "{stdout}");
    // The tree digest of the run holds the copy: a changed file of it does not verify.
    let file = copy("over").join("src/bindings.rs");
    let mut permissions = fs::metadata(&file).unwrap().permissions();
    #[expect(clippy::permissions_set_readonly_false, reason = "the test damages the copy")]
    permissions.set_readonly(false);
    fs::set_permissions(&file, permissions).unwrap();
    fs::write(&file, word("damaged")).unwrap();
    let out = copy("over").ancestors().nth(4).unwrap().file_name().unwrap().to_owned();
    let verified = scratch.sr(&["store", "verify", "--format", "json"]);
    let stdout = String::from_utf8_lossy(&verified.stdout);
    let message = format!(
        "\"code\":\"SR5021\",\"message\":\"`out/{}` in the store does not verify\"",
        out.to_string_lossy()
    );
    assert_eq!(verified.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains(&message), "{stdout}");
}

/// The packages that the output directory of each run of a build script of the tree `tree` ([`scripted`]) holds as
/// copies, sorted. Each other package there is a link to its package in the tree.
fn copies(scratch: &Scratch, tree: &str) -> Vec<Vec<String>> {
    let shared = scratch.0.join("store/src-v1").join(tree).join("crates");
    let mut copies = Vec::new();
    for dir in scratch.outputs() {
        let Ok(entries) = fs::read_dir(dir.join("source").join(tree).join("crates")) else {
            continue;
        };
        let mut copied = Vec::new();
        for entry in entries.map(Result::unwrap) {
            let name = entry.file_name().into_string().unwrap();
            if fs::symlink_metadata(entry.path()).unwrap().is_dir() {
                copied.push(name);
            } else {
                let target = fs::canonicalize(entry.path()).unwrap();
                assert_eq!(target, fs::canonicalize(shared.join(&name)).unwrap(), "{name}");
            }
        }
        copied.sort();
        copies.push(copied);
    }
    copies.sort();
    copies
}

/// Contract (the write rule): the kernel keeps the store read-only to each process of a build script of a
/// dependency, beside its output directory, which holds its private copy. A write through a link of the copy into
/// another package of its tree fails, so the tree that each project shares keeps its commit, and the build fails with
/// SR5009. Its note names the real path that the rule refused and what the rule lets the script write. Catches a rule
/// that a path through a link escapes, as a check of the path before the kernel follows the link does, and a refusal
/// that gives only the message of the host. Oracle: the fixture by hand. `writes` makes `src/added.rs` in `sibling`,
/// the next package of its repository. The test needs a host whose kernel keeps the rule: macOS, Linux with Landlock
/// of ABI 2 or later, or Windows.
#[test]
fn a_dependency_build_script_writes_no_other_package_of_its_tree() {
    let scratch = Scratch::new("script-sibling");
    assert!(
        subrosa::sys::process::contains(),
        "the kernel of this host keeps no write rule: Linux needs Landlock of ABI 2 or later"
    );
    let script = "fn main() {\n    std::fs::write(\"../sibling/src/added.rs\", \"\").unwrap();\n}\n";
    let (url, tree) = scripted(
        &scratch,
        &[
            ("writes", script, &[("src/lib.rs", "")]),
            ("sibling", "fn main() {}\n", &[("src/lib.rs", "")]),
        ],
    );
    scratch.write(
        "app/subrosa.toml",
        &format!(
            "[package]\nname = \"app\"\n\n[deps]\nutil = true\nwrites = {{ git = \"{url}\", branch = \"main\" }}\n"
        ),
    );
    let built = scratch.sr(&["build"]);
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert_eq!(built.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[SR5009]: the build script of `writes` failed"),
        "{stderr}"
    );
    let added = scratch
        .0
        .join("store/src-v1")
        .join(&tree)
        .join("crates/sibling/src/added.rs");
    assert!(!added.exists(), "{}", added.display());
    let real = real(added.parent().unwrap()).join("added.rs");
    // The rule of Windows keeps only the store.
    let only = if cfg!(windows) {
        "in the store, a build script"
    } else {
        "a build script"
    };
    let note = format!(
        "the write rule refused its write of `{}`: {only} of a dependency writes only its package, `OUT_DIR`, and its \
         temporary directory",
        real.display()
    );
    assert!(stderr.contains(&note), "{stderr}");
}

/// Contract (the write rule, a script that passes with Cargo): a build script of a dependency that keeps a cache below the
/// home of the user gets a home of its own in its output, where it finds each entry of the real one. `ort-sys` keeps ONNX
/// Runtime below `~/.cache` so, and names that directory to the linker also when its write there failed. The home of the
/// user stays as it was, and the output holds the cache. So another checkout runs no script, although the script used the
/// network, and `sr store verify` passes. A file of the home that the script read is an input, also when it read it
/// through its own home. As with Cargo, no `cargo:warning` of a git package reaches the user.
///
/// Catches a refused write that the script ignores, so a later step fails with no cause. Catches a result that serves one
/// checkout, a cache in the home, and an edit of the settings that no run takes. Oracle: the fixture by hand. The
/// program prints the word of the cache, which the script took from `~/.settings`. `.cache` of the home is a link, as on
/// a machine with a small home.
#[cfg(unix)]
#[test]
fn a_dependency_build_script_keeps_its_cache_in_a_home_of_its_own() {
    let scratch = Scratch::new("script-home");
    let script = r#"use std::{env, fs, path::PathBuf};

fn main() {
    let home = PathBuf::from(env::var_os("HOME").unwrap());
    let word = fs::read_to_string(home.join(".settings")).unwrap();
    std::net::TcpStream::connect(env::var("WORDS_SERVER").unwrap()).unwrap();
    let cache = home.join(".cache/words/1.0");
    let made = fs::create_dir_all(&cache).map_or_else(|_| env::var_os("OUT_DIR").unwrap().into(), |()| cache.clone());
    fs::write(made.join("word.txt"), word).unwrap();
    println!("cargo:rustc-env=WORD={}", cache.join("word.txt").display());
    println!("cargo:warning=the cache is new");
}
"#;
    let lib = "pub const WORD: &str = include_str!(env!(\"WORD\"));\n";
    let (url, _) = scripted(&scratch, &[("words", script, &[("src/lib.rs", lib)])]);
    let dep = format!("words = {{ git = \"{url}\", branch = \"main\" }}\n");
    scratch.write(
        "app/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\nutil = true\n{dep}"),
    );
    scratch.write("app/src/main.rs", "fn main() {\n    print!(\"{}\", words::WORD);\n}\n");
    let [home, large] = ["home", "large"].map(|name| scratch.0.with_extension(name));
    fs::create_dir(&home).unwrap();
    fs::create_dir(&large).unwrap();
    fs::write(home.join(".settings"), "one").unwrap();
    std::os::unix::fs::symlink(&large, home.join(".cache")).unwrap();
    let two = scratch.0.join("two");
    let trace = scratch.0.with_extension("trace.json");
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let server = server.local_addr().unwrap().to_string();
    let run = |dir: &Path| {
        let mut command = scratch.command(&["--trace", trace.to_str().unwrap(), "run"]);
        command.current_dir(dir).env("HOME", &home).env("WORDS_SERVER", &server);
        let ran = command.output().unwrap();
        let (stdout, stderr) = [ran.stdout, ran.stderr]
            .map(|text| String::from_utf8(text).unwrap())
            .into();
        assert_eq!(ran.status.code(), Some(0), "{stderr}");
        assert!(!stderr.contains("warning"), "{stderr}");
        (stdout, script_runs(&trace))
    };
    assert_eq!(run(&scratch.0).0, "one");
    assert!(super::entries(&large).is_empty());
    super::store::copy_workspace(&scratch, &two, &["app/src/main.rs", "subrosa.lock"]);
    assert_eq!(run(&two), ("one".to_owned(), 0));
    fs::write(home.join(".settings"), "two").unwrap();
    assert_eq!(run(&scratch.0).0, "two");
    fs::remove_file(&trace).unwrap();
    assert_eq!(scratch.sr(&["store", "verify"]).status.code(), Some(0));
}

/// Contract: the build script of a dependency gets an entry of the root `[env]` when it, or a program that it starts, asks
/// for the name. So an entry that names a directory of the checkout binds only the scripts that read it, and a new entry or
/// a new value runs only these again. A shell asks for no name, so a script that starts one gets each entry. Catches a
/// second checkout that runs each script again, a script that keeps the directory of the first one, a shell that finds no
/// value or keeps its result after a new entry, and a script with a shell that runs again after an edit of another crate.
/// Oracle: the values and the count of the scripts that run, by hand. `plain` starts rustc, which asks for each name.
#[test]
fn an_entry_of_env_binds_only_the_dependency_scripts_that_read_it() {
    let scratch = Scratch::new("script-entries");
    let script = |word: &str| format!("fn main() {{\n    println!(\"cargo:rustc-env=WORD={{}}\", {word});\n}}\n");
    let says = |program: &str, args: &str| {
        let ran = format!("std::process::Command::new({program}).args({args}).output().unwrap().stdout");
        script(&format!("String::from_utf8({ran}).unwrap().trim_end()"))
    };
    let (shell, none) = match cfg!(windows) {
        true => (says("\"cmd\"", "[\"/C\", \"echo %PLACE%\"]"), "%PLACE%"),
        false => (says("\"sh\"", "[\"-c\", \"echo $PLACE\"]"), ""),
    };
    let plain = says(
        "std::env::var_os(\"RUSTC\").unwrap()",
        "[\"--print\", \"crate-name\", \"build.rs\"]",
    );
    let asks = script("std::env::var(\"PLACE\").unwrap_or_default()");
    let files: &[(&str, &str)] = &[("src/lib.rs", "pub const WORD: &str = env!(\"WORD\");\n")];
    let (url, _) = scripted(
        &scratch,
        &[
            ("plain", &plain, files),
            ("asks", &asks, files),
            ("shell", &shell, files),
        ],
    );
    let entries = |mode: &str| format!("\n[env]\nPLACE = {{ path = \"place\" }}\nMODE = \"{mode}\"\n");
    scratch.root(&["app", "util"], "");
    let deps = ["plain", "asks", "shell"].map(|name| format!("{name} = {{ git = \"{url}\", branch = \"main\" }}\n"));
    scratch.write(
        "app/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\nutil = true\n{}", deps.concat()),
    );
    let program = "fn main() {\n    print!(\"{}\\n{}\\n{}\", plain::WORD, asks::WORD, shell::WORD);\n}\n";
    scratch.write("app/src/main.rs", program);
    let trace = scratch.0.with_extension("trace.json");
    let run = |dir: &Path| {
        let mut command = scratch.command(&["--trace", trace.to_str().unwrap(), "run"]);
        let ran = command.current_dir(dir).output().unwrap();
        assert_eq!(ran.status.code(), Some(0), "{}", String::from_utf8_lossy(&ran.stderr));
        let said = String::from_utf8(ran.stdout).unwrap();
        let said: Vec<String> = said.split('\n').map(str::to_owned).collect();
        (said, script_runs(&trace))
    };
    // A host can give the directory of the test two names, such as a short one on Windows.
    let places = |dir: &Path| {
        let (said, runs) = run(dir);
        let dir_of = |place: &str| fs::canonicalize(place.strip_suffix("place").unwrap()).unwrap();
        assert_eq!((&*said[0], dir_of(&said[1])), ("build", fs::canonicalize(dir).unwrap()));
        assert_eq!(said[2], said[1]);
        runs
    };
    assert_eq!(run(&scratch.0), (["build", "", none].map(str::to_owned).to_vec(), 3));
    scratch.root(&["app", "util"], &entries("one"));
    assert_eq!(places(&scratch.0), 2);
    let two = scratch.0.join("two");
    super::store::copy_workspace(&scratch, &two, &["app/src/main.rs", "subrosa.lock"]);
    assert_eq!(places(&two), 2);
    scratch.root(&["app", "util"], &entries("two"));
    assert_eq!(places(&scratch.0), 1);
    scratch.write("app/src/main.rs", &format!("// An edit.\n{program}"));
    assert_eq!(places(&scratch.0), 0);
    fs::remove_file(&trace).unwrap();
}

/// Contract: the compile of a library of a dependency gets an entry of the root `[env]` when a macro, or a program that
/// it starts, asks for the name. So an entry that names a directory of the checkout binds only the crates whose macros
/// read it. A shell asks for no name, so a crate whose macro starts one gets each entry. Catches a second checkout that
/// compiles each crate again whose macro starts `cargo`, as `proc-macro-crate` does for `borsh` and `frame-support`: 61
/// crates of Polkadot. Catches the same after each commit, when an entry holds the commit. Also catches a macro that
/// fails with no value or keeps the directory of the first checkout, and a shell that finds no value or keeps its
/// result after a new entry. Oracle: the values and the crates that compile, by hand.
#[test]
fn an_entry_of_env_binds_only_the_dependency_crates_whose_macros_read_it() {
    let scratch = Scratch::new("macro-entries");
    let shell = match cfg!(windows) {
        true => r#""cmd").args(["/C", "if defined PLACE (echo %PLACE%) else exit 1"]"#,
        false => r#""sh").args(["-c", "[ $PLACE ] && echo $PLACE"]"#,
    };
    let macros = format!(
        r#"use {{proc_macro::{{Literal, TokenStream, TokenTree}}, std::{{env, process::Command}}}};
fn text(value: &str) -> TokenStream {{ TokenTree::from(Literal::string(value.trim_end())).into() }}
fn said(command: &mut Command) -> TokenStream {{
    let said = command.output().unwrap();
    assert!(said.status.success());
    text(&String::from_utf8(said.stdout).unwrap())
}}
#[proc_macro] pub fn plain(_: TokenStream) -> TokenStream {{
    let manifest = env::var("CARGO_MANIFEST_DIR").unwrap() + "/Cargo.toml";
    said(Command::new(env::var("CARGO").unwrap()).args(["locate-project", "--manifest-path", &manifest]));
    text("found")
}}
#[proc_macro] pub fn asks(_: TokenStream) -> TokenStream {{ text(&env::var("PLACE").unwrap()) }}
#[proc_macro] pub fn shell(_: TokenStream) -> TokenStream {{ said(Command::new({shell})) }}
"#
    );
    let package = |name: &str, more: &str| format!("[package]\nname = \"{name}\"\nedition = \"2021\"\n{more}");
    scratch.write("up/words/Cargo.toml", &package("words", "\n[lib]\nproc-macro = true\n"));
    scratch.write("up/words/src/lib.rs", &macros);
    let names = ["plain", "asks", "shell"];
    for name in names {
        let manifest = package(name, "\n[dependencies]\nwords = { path = \"../words\" }\n");
        scratch.write(&format!("up/{name}/Cargo.toml"), &manifest);
        let text = format!("pub const WORD: &str = words::{name}!();\n");
        scratch.write(&format!("up/{name}/src/lib.rs"), &text);
    }
    let up = scratch.0.join("up");
    git::run(&up, &["init", "-q"]);
    git::run(&up, &["add", "-A"]);
    git::run(&up, &["commit", "-q", "-m", "one"]);
    let deps = names.map(|name| format!("{name} = {{ git = \"{}\", branch = \"main\" }}\n", git::file_url(&up)));
    scratch.write(
        "app/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\n{}", deps.concat()),
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    print!(\"{}\\n{}\\n{}\", plain::WORD, asks::WORD, shell::WORD);\n}\n",
    );
    let trace = scratch.0.with_extension("trace.json");
    let compiled = |dir: &Path| {
        let mut command = scratch.command(&["--trace", trace.to_str().unwrap(), "run"]);
        let ran = command.current_dir(dir).output().unwrap();
        assert_eq!(ran.status.code(), Some(0), "{}", String::from_utf8_lossy(&ran.stderr));
        let said = String::from_utf8(ran.stdout).unwrap();
        let said: Vec<&str> = said.split('\n').collect();
        // A host can give the directory of the test two names, such as a short one on Windows.
        let place = fs::canonicalize(said[1].strip_suffix("place").unwrap()).unwrap();
        assert_eq!((said[0], place), ("found", fs::canonicalize(dir).unwrap()));
        assert_eq!(said[2], said[1]);
        let text = fs::read_to_string(&trace).unwrap();
        names.map(|name| {
            let action = format!("{{\"name\":\"{name}\",\"cat\":\"action\"");
            (text.split(&action).skip(1)).any(|rest| rest.split('}').next().unwrap().ends_with("{\"reason\":\"ran\""))
        })
    };
    let commit = || git::run(&scratch.0, &["commit", "-q", "--allow-empty", "-m", "one"]);
    git::run(&scratch.0, &["init", "-q"]);
    commit();
    let entries = "\n[env]\nPLACE = { path = \"place\" }\n".to_owned();
    scratch.root(&["app"], &entries);
    assert_eq!(compiled(&scratch.0), [true, true, true]);
    let entries = entries + "COMMIT = { git = \"revision\" }\n";
    scratch.root(&["app"], &entries);
    assert_eq!(compiled(&scratch.0), [true, false, true]);
    let two = scratch.0.join("two");
    super::store::copy_workspace(&scratch, &two, &["app/src/main.rs", "subrosa.lock"]);
    assert_eq!(compiled(&two), [false, true, true]);
    commit();
    assert_eq!(compiled(&scratch.0), [false, false, true]);
    scratch.root(&["app"], &(entries + "SOURCE_DATE_EPOCH = \"0\"\n"));
    assert_eq!(compiled(&scratch.0), [true, false, true]);
    fs::remove_file(&trace).unwrap();
}

/// Contract (the write rule): the `xcrun` that a build script of a dependency starts answers with no error, as under
/// Cargo, and no other dependency chooses its answers. `xcrun` adds each new answer to a cache in the temporary directory
/// of the user, which no `TMPDIR` moves and which the rule keeps read-only. So each script gets its own cache.
///
/// Catches `couldn't create cache file`, which the crate `cc` gives as a warning in each build on a new Mac, such as a
/// runner of GitHub (2026-12-27). Catches a cache that two scripts share: the first one then chooses the program that
/// `/usr/bin/make` starts for the second one. Oracle: `xcrun` alone writes no error for this question. The script asks it
/// through a new name of the developer directory, for which no cache has an answer. Then it puts its own text in its
/// cache. `again` runs the same script after `asks`, and it must not find that text.
#[cfg(target_os = "macos")]
#[test]
fn each_dependency_build_script_asks_xcrun_with_its_own_cache() {
    let scratch = Scratch::new("script-xcrun");
    let script = r#"use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    let cache = env::var_os("xcrun_db").unwrap();
    assert_ne!(fs::read(&cache).unwrap_or_default(), b"asks");
    let selected = Command::new("xcode-select").arg("--print-path").output().unwrap().stdout;
    let new = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("developer");
    std::os::unix::fs::symlink(String::from_utf8(selected).unwrap().trim(), &new).unwrap();
    let ask = ["--show-sdk-version", "--sdk", "macosx"];
    let asked = Command::new("xcrun").args(ask).env("DEVELOPER_DIR", &new).output().unwrap();
    fs::remove_file(new).unwrap();
    assert_eq!((asked.status.code(), String::from_utf8(asked.stderr).unwrap().as_str()), (Some(0), ""));
    fs::remove_file(&cache).unwrap();
    fs::write(cache, "asks").unwrap();
}
"#;
    let after = "[package]\nname = \"again\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = \"build.rs\"\n\n\
                 [build-dependencies]\nasks = { path = \"../asks\" }\n";
    let packages = [
        ("asks", script, &[("src/lib.rs", "")][..]),
        ("again", script, &[("src/lib.rs", ""), ("Cargo.toml", after)]),
    ];
    let (url, _) = scripted(&scratch, &packages);
    scratch.write(
        "app/subrosa.toml",
        &format!(
            "[package]\nname = \"app\"\n\n[deps]\nutil = true\nagain = {{ git = \"{url}\", branch = \"main\" }}\n"
        ),
    );
    let built = scratch.sr(&["build"]);
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert_eq!(built.status.code(), Some(0), "{stderr}");
}

/// Contract (the write rule): the kernel keeps the store read-only to each compile that loads a proc macro,
/// also to a proc macro of a dependency that expands in a crate of the workspace. So a macro that writes its own package
/// in the store fails the compile, and the tree that each project shares keeps its commit. A note of SR5003 names the
/// path that the rule refused and what the rule lets the compile write. Catches a compile of the workspace that no rule
/// contains, where the code of a dependency runs, also when it gets the macro only through a library that exports it
/// again, as `tauri` does. Catches a refusal that gives only the message of the host. Oracle: the fixture by hand.
/// `util::write!()` is `pen::write!()`. It writes `written` beside the manifest that `CARGO_MANIFEST_DIR` named when its
/// crate compiled: its package in the store. The test needs a host whose kernel keeps the rule: macOS, Linux with
/// Landlock of ABI 2 or later, or Windows.
#[test]
fn a_proc_macro_writes_no_package_of_the_store() {
    let scratch = Scratch::new("macro-store");
    assert!(
        subrosa::sys::process::contains(),
        "the kernel of this host keeps no write rule: Linux needs Landlock of ABI 2 or later"
    );
    let manifest = "[package]\nname = \"pen\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\nproc-macro = true\n";
    let lib = "#[proc_macro]\npub fn write(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
               std::fs::write(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/written\"), \"\").unwrap();\n    \
               proc_macro::TokenStream::new()\n}\n";
    scratch.write("pen/Cargo.toml", manifest);
    scratch.write("pen/src/lib.rs", lib);
    let pen = scratch.0.join("pen");
    git::run(&pen, &["init", "-q"]);
    git::run(&pen, &["add", "-A"]);
    git::run(&pen, &["commit", "-q", "-m", "one"]);
    let revision = git::run(&pen, &["rev-parse", "HEAD"]);
    let dep = format!("pen = {{ git = \"{}\", branch = \"main\" }}\n", git::file_url(&pen));
    scratch.write(
        "util/subrosa.toml",
        &format!("[package]\nname = \"util\"\n\n[deps]\n{dep}"),
    );
    scratch.write("util/src/lib.rs", "pub use pen::write;\n");
    scratch.write("app/src/main.rs", "util::write!();\n\nfn main() {}\n");
    let built = scratch.sr(&["build"]);
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert_eq!(built.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("proc macro panicked"), "{stderr}");
    let tree = scratch
        .0
        .join("store/src-v1")
        .join(format!("git-{}", revision.get(..32).unwrap()));
    assert!(tree.is_dir() && !tree.join("written").exists(), "{}", tree.display());
    // The rule of Windows keeps only the store.
    let rule = match cfg!(windows) {
        true => "in the store, such a compile writes only its output directory and its temporary directory",
        false => {
            "such a compile writes only the workspace outside the store, its output directory, and its temporary directory"
        }
    };
    let note = format!(
        "`app` loads a proc macro, and the write rule refused its write of `{}`: {rule}",
        real(&tree).join("written").display()
    );
    assert!(stderr.contains(&note), "{stderr}");
}

/// Contract (`OUT_DIR` of Cargo, and a saved output that never changes): a proc macro can add a file to the `OUT_DIR` of
/// its caller, also through a library that exports it again. `tauri` 2 does both. The compile, rustdoc and a doctest each
/// add the file to a copy of their own, and that of the compile stays with its result. Catches a macro that changes the
/// output of the build script in the store, so `sr store verify` gives SR5021. Catches a macro that finds no file, and
/// one whose write fails, which `asset!(quiet)` ignores: the program then prints `none`. Catches an error of the first
/// start in a build that passes, and a compile that starts twice in each later build. Oracle: the fixture by hand. The
/// build script writes `given`, and the macro adds `asset` to it.
#[test]
fn a_proc_macro_adds_a_file_to_its_own_copy_of_out_dir() {
    let scratch = Scratch::new("macro-out-dir");
    scratch.root(&["app", "pen", "util"], "");
    scratch.write(
        "pen/subrosa.toml",
        "[package]\nname = 'pen'\n[crates.pen]\nkind = 'proc-macro'\n",
    );
    scratch.write(
        "pen/src/lib.rs",
        r##"#[proc_macro]
pub fn asset(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let text = std::fs::read_to_string(dir.join("given.txt")).unwrap() + " asset";
    let added = std::fs::create_dir_all(dir.join("assets")).and_then(|()| std::fs::write(dir.join("assets/a.txt"), text));
    match added {
        Ok(()) => r#"include_str!(concat!(env!("OUT_DIR"), "/assets/a.txt"))"#.parse().unwrap(),
        Err(_) if !input.is_empty() => "\"none\"".parse().unwrap(),
        Err(error) => panic!("{error}"),
    }
}
"##,
    );
    scratch.write("util/subrosa.toml", "[package]\nname = 'util'\n[deps]\npen = true\n");
    scratch.write("util/src/lib.rs", "pub use pen::asset;\n");
    scratch.write("app/subrosa.toml", "[package]\nname = 'app'\n[deps]\nutil = true\n");
    scratch.write(
        "app/build.rs",
        "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
         std::fs::write(format!(\"{out}/given.txt\"), \"given\").unwrap();\n}\n",
    );
    scratch.write(
        "app/src/lib.rs",
        "/// ```\n/// assert_eq!(app::ASSET, \"given asset\");\n/// ```\npub const ASSET: &str = util::asset!();\n",
    );
    let program = |mark: &str| {
        let text = format!("fn main() {{\n    println!(\"{mark}{{}} {{}}\", app::ASSET, util::asset!(quiet));\n}}\n");
        scratch.write("app/src/main.rs", &text);
    };
    let passed = |args: &[&str]| {
        let done = scratch.sr(args);
        let stderr = String::from_utf8_lossy(&done.stderr);
        assert_eq!(done.status.code(), Some(0), "{args:?}");
        assert!(!stderr.contains("error"), "{stderr}");
        String::from_utf8(done.stdout).unwrap()
    };
    program("");
    assert_eq!(passed(&["run"]), "given asset given asset\n");
    passed(&["check"]);
    passed(&["doc"]);
    passed(&["test"]);
    passed(&["store", "verify"]);
    // The next build remembers which compile takes a copy.
    program("again ");
    let trace = scratch.0.with_extension("trace.json");
    let ran = passed(&["--trace", trace.to_str().unwrap(), "run"]);
    assert_eq!(ran, "again given asset given asset\n");
    let starts = fs::read_to_string(&trace)
        .unwrap()
        .matches("\"name\":\"attempt\"")
        .count();
    fs::remove_file(&trace).unwrap();
    assert_eq!(starts, 1);
    passed(&["store", "verify"]);
}

/// Contract (the write rule, SR5078, SR5087): each command that runs the code of a dependency either keeps the write rule
/// or tells one time that this host keeps none. A script that passes after a refused write names it, because a later step
/// can miss the file. Catches a host with no rule that tells nothing, a warning for each action, and a warning on a host
/// that keeps the rule. Catches a refused write that only a failed script tells. Oracle: the fixture by hand. The build
/// scripts of `one` and `two` each try a write into `sibling`, the next package of their repository, and pass. The files
/// in the store show whether the kernel refused the writes. A Linux kernel refuses them from Landlock of ABI 2, and each
/// other host refuses them.
#[test]
fn a_build_keeps_the_write_rule_or_tells_one_time_that_the_host_has_none() {
    let scratch = Scratch::new("script-unruled");
    let script =
        |name: &str| format!("fn main() {{\n    drop(std::fs::write(\"../sibling/src/{name}.rs\", \"\"));\n}}\n");
    let (url, tree) = scripted(
        &scratch,
        &[
            ("one", &script("one"), &[("src/lib.rs", "")]),
            ("two", &script("two"), &[("src/lib.rs", "")]),
            ("sibling", "fn main() {}\n", &[("src/lib.rs", "")]),
        ],
    );
    let dep = |name: &str| format!("{name} = {{ git = \"{url}\", branch = \"main\" }}\n");
    scratch.write(
        "app/subrosa.toml",
        &format!(
            "[package]\nname = \"app\"\n\n[deps]\nutil = true\n{}{}",
            dep("one"),
            dep("two")
        ),
    );
    let built = scratch.sr(&["build"]);
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert_eq!(built.status.code(), Some(0), "{stderr}");
    let sibling = scratch.0.join("store/src-v1").join(&tree).join("crates/sibling/src");
    let wrote = ["one.rs", "two.rs"].map(|file| sibling.join(file).exists());
    let told = stderr
        .matches("warning[SR5078]: this host keeps no write rule for the code of a dependency")
        .count();
    let expected = if wrote[0] { (1, [true; 2]) } else { (0, [false; 2]) };
    assert_eq!((told, wrote), expected, "{stderr}");
    let sibling = real(&sibling);
    let named = ["one", "two"].map(|name| {
        let file = sibling.join(format!("{name}.rs"));
        let told = format!(
            "warning[SR5087]: the build script of `{name}` passed, but the write rule refused its write of `{}`",
            file.display()
        );
        stderr.matches(&told).count()
    });
    assert_eq!(named, wrote.map(|wrote| usize::from(!wrote)), "{stderr}");
}

/// The real path of `path`, in the form that a diagnostic names: on Windows with no `\\?\` before it.
pub(super) fn real(path: &Path) -> PathBuf {
    let real = fs::canonicalize(path).unwrap();
    let plain = real.to_str().unwrap().strip_prefix(r"\\?\").map(PathBuf::from);
    plain.unwrap_or(real)
}

/// Contract: a build script of a dependency can fail with no write
/// below its package. Its build then fails after one run, with SR5009. Catches a second run for each failure, which has
/// no bound for a script that runs a long C build. Oracle: the fixture by hand. The script reads a file of its package
/// and exits with code 3.
#[test]
fn a_dependency_build_script_that_fails_runs_once() {
    let scratch = Scratch::new("script-fails");
    let script = "fn main() {\n    assert!(std::fs::read_to_string(\"src/lib.rs\").unwrap().is_empty());\n    \
                  std::process::exit(3);\n}\n";
    let (url, _) = scripted(&scratch, &[("fails", script, &[("src/lib.rs", "")])]);
    scratch.write(
        "app/subrosa.toml",
        &format!(
            "[package]\nname = \"app\"\n\n[deps]\nutil = true\nfails = {{ git = \"{url}\", branch = \"main\" }}\n"
        ),
    );
    let trace = scratch.0.with_extension("trace.json");
    let built = scratch.sr(&["--trace", trace.to_str().unwrap(), "build"]);
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert_eq!(built.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[SR5009]: the build script of `fails` failed: it exited with code 3"),
        "{stderr}"
    );
    assert_eq!(script_runs(&trace), 1);
    fs::remove_file(&trace).unwrap();
}

/// Contract: a dependency script that writes below its package through a program builds once on each Unix host, on its
/// private copy. On macOS no tracer enters `/bin/sh`, so no trace shows its write, and the stamp of the copy shows it.
/// A run that lacks a declared variable goes again with that variable. A run that changed nothing keeps a link in
/// place of its copy, also when it started a program with no record. A script that fails after such a program fails
/// its build after one run (SR5009).
///
/// Catches a write that no trace shows and that the run loses with its copy, and a copy that a run that wrote nothing
/// keeps. Catches a run that goes again more than once. Oracle: the fixture by hand. `shell` replaces the text of a
/// committed file through `/bin/sh`. `needs` runs a shell, then fails without `SUBROSA_TEST_NEEDED`, which the test
/// sets. `broken` runs a shell that exits with code 1.
#[cfg(unix)]
#[test]
fn a_dependency_build_script_that_writes_through_a_shell_runs_once_on_its_private_copy() {
    let scratch = Scratch::new("script-shell");
    let shell = |command: &str| {
        format!(
            "fn main() {{\n    let status = std::process::Command::new(\"/bin/sh\")\n        \
             .args([\"-c\", {command:?}])\n        .status()\n        .unwrap();\n    assert!(status.success());\n}}\n"
        )
    };
    let writes = shell("echo 'pub const WORD: &str = \"shell\";' > src/bindings.rs");
    let committed = "pub const WORD: &str = \"committed\";\n";
    let needs = "fn main() {\n    println!(\"cargo:rerun-if-env-changed=SUBROSA_TEST_NEEDED\");\n    \
                 let status = std::process::Command::new(\"/bin/sh\").args([\"-c\", \"true\"]).status().unwrap();\n    \
                 assert!(status.success());\n    \
                 let value = std::env::var(\"SUBROSA_TEST_NEEDED\").unwrap();\n    \
                 println!(\"cargo:rustc-env=NEEDED={value}\");\n}\n";
    let (url, tree) = scripted(
        &scratch,
        &[
            (
                "shell",
                &writes,
                &[("src/lib.rs", "pub mod bindings;\n"), ("src/bindings.rs", committed)],
            ),
            (
                "needs",
                needs,
                &[("src/lib.rs", "pub const NEEDED: &str = env!(\"NEEDED\");\n")],
            ),
            ("broken", &shell("exit 1"), &[("src/lib.rs", "")]),
        ],
    );
    let manifest = |deps: &str| format!("[package]\nname = \"app\"\n\n[deps]\nutil = true\n{deps}");
    let dep = |name: &str| format!("{name} = {{ git = \"{url}\", branch = \"main\" }}\n");
    scratch.write(
        "app/subrosa.toml",
        &manifest(&format!("{}{}", dep("shell"), dep("needs"))),
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{} {} {}\", util::greet(), shell::bindings::WORD, needs::NEEDED);\n}\n",
    );
    let trace = scratch.0.with_extension("trace.json");
    let build = || {
        let mut command = scratch.command(&["--trace", trace.to_str().unwrap(), "build"]);
        command.env("SUBROSA_TEST_NEEDED", "here").output().unwrap()
    };
    let built = build();
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert_eq!(built.status.code(), Some(0), "{stderr}");
    assert_eq!(
        script_runs(&trace),
        3,
        "shell runs once, and needs twice: its first run lacks its variable"
    );
    let ran = Command::new(scratch.0.join("target/debug/app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "hi shell here\n");
    // Only the run that wrote keeps its copy.
    let empty: Vec<&str> = Vec::new();
    assert_eq!(copies(&scratch, &tree), [empty, vec!["shell"]]);
    scratch.write("app/subrosa.toml", &manifest(&dep("broken")));
    let failed = build();
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert_eq!(failed.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[SR5009]: the build script of `broken` failed: it exited with code 101"),
        "{stderr}"
    );
    assert_eq!(script_runs(&trace), 1);
    fs::remove_file(&trace).unwrap();
}

/// Contract: `sr vendor` copies locked git revision trees to `git/<revision>/`. The store acquires
/// and supplies them. A build with an empty store copies the tree from there into the store with its package index,
/// starts no git process, and builds offline. A second `sr vendor` copies nothing, and a directory that lacks the
/// tree is SR4001, which names its path. Each copy keeps the executable bit of each file that the tree marks, and no
/// other file takes one. Catches vendor directories without git trees, git use instead of copied trees, missing
/// package indexes preventing internal path bindings, and repeated copies. Catches lost or added executable bits.
/// Oracle: program output, `process` trace spans, the modes that the commit records, and hand-counted summaries for
/// `util`, `gitinner`, `gitdep`, and `app`.
#[test]
fn sr_vendor_copies_each_git_tree_that_a_build_reads() {
    let scratch = Scratch::new("vendor-git");
    let up = scratch.0.join("up");
    scratch.write(
        "up/Cargo.toml",
        "[package]\nname = \"gitdep\"\nversion = \"0.2.0\"\nedition = \"2021\"\n\n[dependencies]\ngitinner = { path = \"crates/inner\" }\n",
    );
    scratch.write(
        "up/src/lib.rs",
        "pub fn word() -> &'static str {\n    gitinner::WORD\n}\n",
    );
    scratch.write(
        "up/crates/inner/Cargo.toml",
        "[package]\nname = \"gitinner\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    scratch.write("up/crates/inner/src/lib.rs", "pub const WORD: &str = \"git\";\n");
    // A script that the tree marks executable, beside files that it does not mark.
    scratch.write("up/run.sh", "#!/bin/sh\n");
    #[cfg(unix)]
    let executable = |path: &Path| {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o111 != 0
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(up.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    git::run(&up, &["init", "-q"]);
    git::run(&up, &["add", "-A"]);
    git::run(&up, &["commit", "-q", "-m", "one"]);
    let revision = git::run(&up, &["rev-parse", "HEAD"]);
    let url = git::file_url(&up);
    scratch.write(
        "app/subrosa.toml",
        &format!(
            "[package]\nname = \"app\"\n\n[deps]\nutil = true\ngitdep = {{ git = \"{url}\", branch = \"main\" }}\n"
        ),
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{} {}\", util::greet(), gitdep::word());\n}\n",
    );
    let vendor = || {
        let output = scratch.sr(&["vendor"]);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let last = summary(&output).lines().last().unwrap_or_default().to_owned();
        assert_eq!(output.status.code(), Some(0), "{stderr}");
        last
    };
    assert_eq!(vendor(), "Finished vendor · 1 lock, 1 source, 1 fetched");
    let copy = scratch.0.join("vendor/git").join(&revision);
    for file in ["Cargo.toml", "src/lib.rs", "crates/inner/src/lib.rs"] {
        assert!(copy.join(file).is_file(), "{file}");
    }
    #[cfg(unix)]
    assert_eq!(
        (executable(&copy.join("run.sh")), executable(&copy.join("src/lib.rs"))),
        (true, false)
    );
    assert_eq!(vendor(), "Finished vendor · 1 lock, 1 source, 0 fetched");
    drop(subrosa::sys::fs::remove_protected(&scratch.0.join("store")));
    let trace = scratch.0.with_extension("trace.json");
    let built = scratch.sr(&["--trace", trace.to_str().unwrap(), "build", "--offline"]);
    assert_eq!(
        (built.status.code(), summary(&built)),
        (Some(0), "profile=dev · 4 compiled, 0 reused\n".to_owned()),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    assert_eq!(git::processes(&fs::read_to_string(&trace).unwrap()), 0, "no git");
    fs::remove_file(&trace).unwrap();
    #[cfg(unix)]
    {
        let tree = (scratch.0.join("store/src-v1")).join(format!("git-{}", revision.get(..32).unwrap()));
        assert_eq!(
            (executable(&tree.join("run.sh")), executable(&tree.join("src/lib.rs"))),
            (true, false)
        );
    }
    let ran = Command::new(scratch.0.join("target/debug/app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "hi git\n");
    // A resolve reads the package index of the copy in the store: the path dependency of the tree binds offline.
    scratch.write(
        "app/subrosa.toml",
        &format!(
            "[package]\nname = \"app\"\n\n[deps]\nutil = true\ngitdep = {{ git = \"{url}\", branch = \"main\" }}\n\
             gitinner = {{ git = \"{url}\", branch = \"main\" }}\n"
        ),
    );
    let relocked = scratch.sr(&["lock", "--offline"]);
    assert_eq!(relocked.status.code(), Some(0));
    drop(subrosa::sys::fs::remove_protected(&copy));
    drop(subrosa::sys::fs::remove_protected(&scratch.0.join("store")));
    let short = scratch.sr(&["build", "--offline"]);
    let stderr = String::from_utf8_lossy(&short.stderr).replace("\r\n", "\n");
    let missing = format!("error[SR4001]: the vendor directory holds no tree of `{url}` at {revision}\n");
    assert_eq!(
        (short.status.code(), stderr.starts_with(&missing)),
        (Some(1), true),
        "{stderr}"
    );
}

/// The build script of a package of `sr package`: it reads `data/table.txt` and writes it as Rust into `OUT_DIR`.
pub(super) const TABLE: &str = "fn main() {\n    let table = std::fs::read_to_string(\"data/table.txt\").unwrap();\n    \
     let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
     std::fs::write(format!(\"{out}/table.rs\"), format!(\"{table:?}\")).unwrap();\n    \
     println!(\"cargo::rerun-if-changed=data/table.txt\");\n}\n";

/// Writes the publishable member `app` of `members` into `scratch`: a library that holds the table of its build
/// script, a binary that prints it, `tests/main.rs`, `README.md`, and `data/`.
pub(super) fn publishable(scratch: &Scratch, members: &str) {
    let pin = pinned::channel();
    scratch.write(
        "subrosa.toml",
        &format!("[workspace]\nmembers = [{members}]\n\n[toolchain]\nchannel = \"{pin}\"\n"),
    );
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nlicense = \"MIT\"\ndescription = \"Prints a table.\"\n\
         publish = [\"crates-io\"]\n",
    );
    scratch.write("app/build.rs", TABLE);
    scratch.write(
        "app/src/lib.rs",
        "pub fn table() -> &'static str {\n    include!(concat!(env!(\"OUT_DIR\"), \"/table.rs\"))\n}\n",
    );
    scratch.write("app/src/main.rs", "fn main() {\n    print!(\"{}\", app::table());\n}\n");
    scratch.write(
        "app/tests/main.rs",
        "#[test]\nfn reads() {\n    assert!(!app::table().is_empty());\n}\n",
    );
    scratch.write("app/README.md", "# app\n");
    scratch.write("app/data/table.txt", "the table\n");
    scratch.write("app/data/other.txt", "the other table\n");
}

/// The value of the key `key` of the first `package` record of the JSON lines `stdout`.
pub(super) fn packaged(stdout: &[u8], key: &str) -> String {
    let stdout = String::from_utf8_lossy(stdout);
    let record = (stdout.lines())
        .find(|line| line.starts_with(r#"{"type":"package","#))
        .unwrap();
    let value = record.split_once(&format!(r#""{key}":"#)).unwrap().1;
    value.split([',', '}']).next().unwrap().trim_matches('"').to_owned()
}

/// The text of the file `name` at the top of the archive at `path`, through the gzip and tar readers of subrosa.
pub(super) fn archived(path: &Path, name: &str) -> String {
    use subrosa::format::{gzip, tar};
    let mut bytes = Vec::new();
    let mut inflate = |inflated: &[u8]| {
        bytes.extend_from_slice(inflated);
        std::ops::ControlFlow::Continue(())
    };
    gzip::Reader::default()
        .read(&fs::read(path).unwrap(), &mut inflate)
        .unwrap();
    let (mut file, mut inside) = (Vec::new(), false);
    let mut take = |event: tar::Event<'_>| match event {
        tar::Event::Entry(entry) => inside = entry.path.split(|&byte| byte == b'/').nth(1) == Some(name.as_bytes()),
        tar::Event::Data(data) if inside => file.extend_from_slice(data),
        _ => {}
    };
    tar::Reader::default().read(&bytes, &mut take).unwrap();
    String::from_utf8(file).unwrap()
}

/// Contract: an absolute path dependency through a link names the member there while the link leads into the
/// workspace. Once the link leads outside, it names the package there. The engine tracks the real path of each
/// directory that decides the answer. Catches a warm build that keeps the member of the old target of the link. Oracle: the text
/// of each package, by hand. Two warm runs before the change leave no racy stamp, so the third run reuses each answer
/// whose tracked inputs did not change.
#[cfg(unix)]
#[test]
fn an_absolute_path_through_a_link_names_the_package_where_the_link_leads() {
    let scratch = Scratch::new("retargeted-link");
    let base = scratch.0.parent().unwrap();
    let (link, outside) = (base.join("link"), base.join("outside"));
    let root = format!(
        "[workspace]\nmembers = [\"app\", \"greet\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    let app = format!(
        "[package]\nname = \"app\"\n\n[deps]\ngreet = {{ path = {:?} }}\n",
        link.join("greet")
    );
    scratch.write("app/subrosa.toml", &app);
    scratch.write("app/src/main.rs", "fn main() {\n    println!(\"{}\", greet::WHO);\n}\n");
    scratch.write("greet/subrosa.toml", "[package]\nname = \"greet\"\n");
    scratch.write("greet/src/lib.rs", "pub const WHO: &str = \"member\";\n");
    fs::create_dir_all(outside.join("greet/src")).unwrap();
    let cargo = "[package]\nname = \"greet\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
    fs::write(outside.join("greet/Cargo.toml"), cargo).unwrap();
    fs::write(outside.join("greet/src/lib.rs"), "pub const WHO: &str = \"outside\";\n").unwrap();
    std::os::unix::fs::symlink(&*scratch.0, &link).unwrap();
    let run = || String::from_utf8(scratch.sr(&["run", "-p", "app"]).stdout).unwrap();
    assert_eq!([run(), run()], ["member\n", "member\n"]);
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    assert_eq!(run(), "outside\n");
}

/// `sr build --deps` builds each third-party unit of a request from the manifests and the lock alone. It reads no
/// first-party source file, also for a member proc macro and a member build script, whose third-party inputs build for
/// the host. The later build compiles only first-party units. `sr query --view skeleton` gives equal bytes after a
/// first-party source edit and a first-party version change, and other bytes after a feature change. Catches a deps
/// build that needs a member source or misses a unit, a plan of the deps build whose third-party keys differ from those
/// of the full build, and a skeleton that copies each manifest as it is. Oracle: the fixture, by hand. The deps build
/// compiles the build script of `leaf`, `leaf` for the host (for `mac` and the build script of `app`) and for the
/// target (for `mid`), with one run of the script for each, and `mid`: 6 actions. The full build reuses each of them,
/// and adds the proc macro `mac`, the build script of `app` and its run, and `app`: 4 actions.
#[test]
fn a_deps_build_reads_the_manifests_alone_and_the_later_build_compiles_only_first_party_units() {
    let scratch = Scratch::new("deps");
    fs::remove_dir_all(scratch.0.join("util")).unwrap();
    scratch.root(&["app", "mac"], "");
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nmac = true\nmid = \"1\"\n\n[build-deps]\nleaf = \"1\"\n",
    );
    scratch.write(
        "mac/subrosa.toml",
        "[package]\nname = \"mac\"\n\n[deps]\nleaf = \"1\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
    );
    let line = |name: &str, deps: &str, digit: char| {
        format!(
            "{{\"name\":\"{name}\",\"vers\":\"1.0.0\",\"deps\":[{deps}],\"cksum\":\"{}\",\"features\":{{\"loud\":[]}},\
             \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            digit.to_string().repeat(64)
        )
    };
    let leaf = r#"{"name":"leaf","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}"#;
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    scratch.write("registry/le/af/leaf", &line("leaf", "", '1'));
    scratch.write("registry/3/m/mid", &line("mid", leaf, '2'));
    let leaf = registry_tree("leaf", '1');
    scratch.write(
        &format!("{leaf}/Cargo.toml"),
        "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\nedition = \"2021\"\nbuild = \"build.rs\"\n\n\
         [features]\nloud = []\n",
    );
    scratch.write(
        &format!("{leaf}/build.rs"),
        "fn main() {\n    println!(\"cargo::rustc-check-cfg=cfg(built)\");\n    println!(\"cargo::rustc-cfg=built\");\n}\n",
    );
    scratch.write(&format!("{leaf}/src/lib.rs"), "pub const BUILT: bool = cfg!(built);\n");
    let mid = registry_tree("mid", '2');
    scratch.write(
        &format!("{mid}/Cargo.toml"),
        "[package]\nname = \"mid\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\nleaf = \"1\"\n\n\
         [features]\nloud = []\n",
    );
    scratch.write(&format!("{mid}/src/lib.rs"), "pub const BUILT: bool = leaf::BUILT;\n");
    let index = format!("index={}", scratch.0.join("registry").display());
    let run = |args: &[&str]| scratch.sr(&[&["--set", &index][..], args].concat());
    let deps = run(&["build", "--deps"]);
    let locked = "Locked subrosa.lock: added leaf 1 1.0.0\nLocked subrosa.lock: added mid 1 1.0.0\n";
    assert_eq!(
        (deps.status.code(), summary(&deps)),
        (Some(0), format!("{locked}profile=dev · 6 compiled, 0 reused\n"))
    );
    scratch.write(
        "app/build.rs",
        "fn main() {\n    assert!(leaf::BUILT);\n    println!(\"cargo::rustc-env=SCRIPT=ran\");\n}\n",
    );
    scratch.write(
        "mac/src/lib.rs",
        "#[proc_macro]\npub fn built(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
         leaf::BUILT.to_string().parse().unwrap()\n}\n",
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{} {} {}\", mac::built!(), mid::BUILT, env!(\"SCRIPT\"));\n}\n",
    );
    let full = run(&["build"]);
    assert_eq!(
        (full.status.code(), summary(&full)),
        (Some(0), "profile=dev · 4 compiled, 6 reused\n".to_owned())
    );
    let ran = Command::new(scratch.0.join("target/debug/app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "true true ran\n");
    let skeleton = |out: &str| {
        let written = run(&[
            "query",
            "--view",
            "skeleton",
            "--out",
            &scratch.0.join(out).display().to_string(),
        ]);
        assert_eq!(
            (written.status.code(), summary(&written)),
            (Some(0), "Finished query · 4 files written\n".to_owned())
        );
        ["subrosa.toml", "subrosa.lock", "app/subrosa.toml", "mac/subrosa.toml"]
            .map(|file| fs::read_to_string(scratch.0.join(out).join(file)).unwrap())
    };
    let before = skeleton("out/before");
    assert_eq!(before[1], fs::read_to_string(scratch.0.join("subrosa.lock")).unwrap());
    assert_eq!(
        before[2],
        "[build-deps]\nleaf = \"1\"\n\n[deps]\nmac = true\nmid = \"1\"\n\n[package]\nname = \"app\"\n"
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"edited {}\", mid::BUILT);\n}\n",
    );
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\nversion = \"2.0.0\"\n\n[deps]\nmac = true\nmid = \"1\"\n\n[build-deps]\nleaf = \"1\"\n",
    );
    assert_eq!(skeleton("out/edited"), before);
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nmac = true\nmid = { version = \"1\", features = [\"loud\"] }\n\n\
         [build-deps]\nleaf = \"1\"\n",
    );
    let featured = skeleton("out/featured");
    assert_eq!(
        featured[2],
        "[build-deps]\nleaf = \"1\"\n\n[deps]\nmac = true\nmid = { features = [\"loud\"], version = \"1\" }\n\n\
         [package]\nname = \"app\"\n"
    );
}
