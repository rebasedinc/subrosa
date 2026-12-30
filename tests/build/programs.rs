//! The saved results of the compilers that a build script starts.

use super::Scratch;
use super::json::Json;
use super::pinned;
use super::records;
use super::sources::{registry_line, registry_tree};
use std::fs;
use std::process::Command;

/// A compiler. The object holds the ID of its process, the path of the object, the source, and the header beside it. So
/// each object shows whether its compiler ran again. It takes longer than the shortest run that subrosa notes.
const COMPILER: &str = r#"#include <stdio.h>
#include <unistd.h>

static void copy(const char *path, FILE *to) {
    char text[64];
    FILE *from = fopen(path, "r");
    fwrite(text, 1, fread(text, 1, sizeof text, from), to);
    fclose(from);
}

int main(int argc, char **argv) {
    FILE *object = fopen(argv[4], "w");
    fprintf(object, "%d %s ", (int)getpid(), argv[4]);
    copy(argv[2], object);
    copy(access("c/overlay.h", F_OK) == 0 ? "c/overlay.h" : "c/shared.h", object);
    fprintf(object, "\n");
    usleep(30000);
    printf("made %s\n", argv[4]);
    return argc == 5 ? fclose(object) : 1;
}
"#;

/// The build script makes the compilers `gcc`, `c++` and `nvcc`, and compiles each source of `c/`: a `.c` file with the
/// first, a `.cc` file with the second, and a `.cu` file to PTX with the third. It names an object as the crate `cc` does,
/// by a hash of the directory of the source.
const SCRIPT: &str = r#"use std::{env, fs, hash::{DefaultHasher, Hash, Hasher}, process::Command};

fn main() {
    println!("cargo::rerun-if-changed=c\ncargo::rerun-if-env-changed=AGAIN");
    let out = env::var("OUT_DIR").unwrap();
    let mut hasher = DefaultHasher::new();
    env::current_dir().unwrap().hash(&mut hasher);
    let hash = format!("{:016x}", hasher.finish());
    assert!(Command::new("cc").args(["compiler.c", "-o", &format!("{out}/gcc")]).status().unwrap().success());
    for name in ["c++", "nvcc"] {
        fs::copy(format!("{out}/gcc"), format!("{out}/{name}")).unwrap();
    }
    let mut text = format!("{out}/{hash}-\n");
    for part in ["a", "b"] {
        let ways = [("gcc", "-c", "c"), ("c++", "-c", "cc"), ("nvcc", "--ptx", "cu")];
        let (tool, option, source) = ways
            .map(|(tool, option, end)| (format!("{out}/{tool}"), option, format!("c/{part}.{end}")))
            .into_iter().find(|(.., source)| fs::exists(source).unwrap()).unwrap();
        let object = format!("{out}/{hash}-{part}.o");
        let ran = Command::new(tool).args([option, &source, "-o", &object]).output().unwrap();
        assert_eq!(String::from_utf8(ran.stdout).unwrap(), format!("made {object}\n"));
        text += &fs::read_to_string(&object).unwrap();
    }
    fs::write(format!("{out}/objects"), text).unwrap();
}
"#;

/// Writes the package `dir`, whose script compiles `c/a.cc` and the source `b`.
fn package(scratch: &Scratch, dir: &str, b: &str) {
    scratch.write(&format!("{dir}/build.rs"), SCRIPT);
    scratch.write(&format!("{dir}/compiler.c"), COMPILER);
    for (name, text) in [("a.cc", "a1"), (b, "b1"), ("shared.h", "h1")] {
        scratch.write(&format!("{dir}/c/{name}"), text);
    }
}

/// Runs `app`, which prints the objects of its script. Gives the start of the path of each object, and the process that
/// made each one. `texts` holds the source and the header of each object, by hand.
fn made(app: &std::path::Path, texts: [&str; 2]) -> (String, [String; 2]) {
    let ran = Command::new(app).output().unwrap();
    let printed = String::from_utf8(ran.stdout).unwrap();
    let lines: Vec<&str> = printed.lines().collect();
    let [out, a, b] = lines[..] else { panic!("{printed}") };
    let process = |line: &str, part: &str, text: &str| {
        let (process, rest) = line.split_once(' ').unwrap();
        assert_eq!(rest, format!("{out}{part}.o {text}"));
        process.to_owned()
    };
    (out.to_owned(), [process(a, "a", texts[0]), process(b, "b", texts[1])])
}

/// Contract: after an edit, a build script of the workspace compiles again only the C and C++ sources that changed, and
/// each output is that of a clean build. A changed source and a changed header compile again, and so does a source whose
/// earlier object is damaged or gone. Catches a script that compiles each source again (each edit of a project with C++
/// parts), an old object after an edit of a header, an object with the output directory of an earlier run, and an object
/// with other bytes than its compiler wrote. Oracle: the compiler of the fixture writes the ID of its process and what it
/// read, so the ID of an object changes only when the compiler ran again.
/// Two changes to an optional header catch reuse of the wrong compiler records on the first edit after undo.
/// Verification must start both compilers. Only their objects and the list of objects can differ.
/// This catches a second run that skips the recorder and reports different inputs for the same commands.
#[test]
fn an_edit_compiles_only_the_changed_part_of_a_build_script() {
    let scratch = Scratch::new("programs");
    package(&scratch, "app", "b.c");
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    print!(\"{}\", include_str!(concat!(env!(\"OUT_DIR\"), \"/objects\")));\n}\n",
    );
    let app = scratch.0.join("target/debug/app");
    let build = |edits: &[(&str, &str)], texts| {
        for (name, text) in edits {
            scratch.write(&format!("app/c/{name}"), text);
        }
        assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
        made(&app, texts)
    };
    let (_, [a1, b1]) = build(&[], ["a1h1", "b1h1"]);
    let (_, [a2, b2]) = build(&[("a.cc", "a2")], ["a2h1", "b1h1"]);
    assert_ne!(a2, a1);
    assert_eq!(b2, b1);
    for (header, texts) in [("h3", ["a2h3", "b1h3"]), ("h4", ["a2h4", "b1h4"])] {
        let (_, [a, b]) = build(&[("overlay.h", header)], texts);
        assert!(a != a2 && b != b2, "{a} {b}");
        fs::remove_file(scratch.0.join("app/c/overlay.h")).unwrap();
        let (_, [a, b]) = build(&[], ["a2h1", "b1h1"]);
        assert_eq!([&a, &b], [&a2, &b2]);
    }
    let (_, [a3, b3]) = build(&[("b.c", "b2")], ["a2h1", "b2h1"]);
    assert_eq!(a3, a2);
    assert_ne!(b3, b2);
    let verified = scratch.sr(&["build", "--verify-reuse", "--format", "json"]);
    let stdout = String::from_utf8(verified.stdout).unwrap();
    let run = records(&stdout, "verified")
        .into_iter()
        .map(Json::parse)
        .find(|unit| *unit.get("run") == Json::Bool(true))
        .unwrap();
    assert_eq!(verified.status.code(), Some(1), "{stdout}");
    let differences = run.get("differences").texts();
    let [a, b, list] = differences[..] else {
        panic!("{stdout}")
    };
    assert!(
        a.contains("-a.o` differs") && b.contains("-b.o` differs") && list.contains("/objects` differs"),
        "{stdout}"
    );
    let (out, [a4, b4]) = build(&[("shared.h", "h2")], ["a2h2", "b2h2"]);
    assert!(a4 != a3 && b4 != b3, "{a4} {b4}");
    // The objects of the last run are the source of the next one.
    let object = |part: &str| format!("{out}{part}.o");
    fs::remove_file(object("a")).unwrap();
    fs::write(object("a"), "damaged").unwrap();
    fs::remove_file(object("b")).unwrap();
    let (_, [a5, b5]) = build(&[("unused.h", "")], ["a2h2", "b2h2"]);
    assert!(a5 != a4 && b5 != b4, "{a5} {b5}");
}

/// An environment request can restart a script after it packed its objects. The restart must check each object.
/// The compiler IDs catch a second compile of the unchanged file or reuse of an object the script removed.
/// The marker catches a restart in a populated output directory.
#[test]
fn a_restart_checks_each_compiler_result_in_a_fresh_directory() {
    let scratch = Scratch::new("programs-restart");
    scratch.write("ws/subrosa.toml", &super::manifest(&["app"], ""));
    scratch.write("ws/app/subrosa.toml", "[package]\nname = \"app\"\n");
    scratch.write("ws/app/src/main.rs", "fn main() {}\n");
    package(&scratch, "ws/app", "b.cu");
    let steps = scratch.0.join("steps");
    let compile = SCRIPT.strip_suffix("}\n").unwrap();
    let script = format!(
        r#"{compile}
    use std::io::Write;
    fs::File::create_new(format!("{{out}}/private")).unwrap();
    fs::remove_file(format!("{{out}}/{{hash}}-b.o")).unwrap();
    let objects = fs::read_to_string(format!("{{out}}/objects")).unwrap();
    let mut steps = fs::OpenOptions::new().create(true).append(true).open({steps:?}).unwrap();
    steps.write_all(objects.as_bytes()).unwrap();
}}
"#
    );
    scratch.write("ws/app/build.rs", &script);
    let built = scratch
        .command(&["build"])
        .current_dir(scratch.0.join("ws"))
        .env("AGAIN", "yes")
        .output()
        .unwrap();
    assert_eq!(
        built.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let text = fs::read_to_string(steps).unwrap();
    let lines: Vec<_> = text.lines().map(|line| line.split(' ').next().unwrap()).collect();
    let [_, first, removed, _, kept, rebuilt] = lines[..] else {
        panic!("{text}")
    };
    assert_eq!(first, kept, "{text}");
    assert_ne!(removed, rebuilt, "{text}");
}

/// Contract: a build script of a registry package that runs again compiles no unchanged C++ source and no unchanged CUDA
/// kernel again. The script runs on a private copy of its package, so each path differs between two runs. Catches an
/// update of Rust or of a variable that compiles a large C++ library again, an edit of one PTX kernel that compiles each
/// other one, and an object with a path of an earlier run. Oracle: that of
/// [`an_edit_compiles_only_the_changed_part_of_a_build_script`].
#[test]
fn a_build_script_of_a_package_that_runs_again_compiles_nothing_again() {
    let scratch = Scratch::new("package-programs");
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let pin = pinned::channel();
    scratch.write(
        "one/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\nmid = \"1\"\n\n[toolchain]\nchannel = \"{pin}\"\n"),
    );
    scratch.write("one/src/main.rs", "fn main() {\n    print!(\"{}\", mid::OBJECTS);\n}\n");
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    scratch.write("registry/3/m/mid", &registry_line("mid", "", '8'));
    let mid = registry_tree("mid", '8');
    scratch.write(
        &format!("{mid}/Cargo.toml"),
        "[package]\nname = \"mid\"\nversion = \"1.0.0\"\nedition = \"2021\"\nbuild = \"build.rs\"\n",
    );
    scratch.write(
        &format!("{mid}/src/lib.rs"),
        "pub const OBJECTS: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/objects\"));\n",
    );
    package(&scratch, &mid, "b.cu");
    let index = format!("index={}", scratch.0.join("registry").display());
    let build = |again: &str| {
        let mut command = scratch.command(&["build", "--set", &index]);
        let built = command
            .current_dir(scratch.0.join("one"))
            .env("AGAIN", again)
            .output()
            .unwrap();
        assert_eq!(
            built.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        made(&scratch.0.join("one/target/debug/app"), ["a1h1", "b1h1"])
    };
    let ((first, made_first), (second, made_second)) = (build("1"), build("2"));
    assert_ne!(first, second);
    assert_eq!(made_first, made_second);
}
