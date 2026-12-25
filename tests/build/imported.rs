//! Builds of imported Cargo workspaces, and the checks of their minimum compiler.

use super::Scratch;
use super::cargo;
use super::coded;
use super::compiled;
use super::imported;
use super::json::Json;
use super::old_rustc;
use super::pinned;
use super::records;
use super::registry::Registry;
use super::unused;
use std::fs;
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::process::Command;

/// An imported script must reuse unchanged Cargo files and invalidate their native metadata independently.
/// A repeated run changes OUT_DIR. A stale result hides a changed timestamp or a replacement with identical bytes.
#[test]
fn an_imported_script_reuses_generated_cargo_metadata() {
    let scratch = Scratch::new("served-stat");
    let run = imported(
        &scratch,
        &[
            ("Cargo.toml", "[workspace]\nmembers=['app']\nresolver='3'\n"),
            (
                "app/Cargo.toml",
                "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n",
            ),
            (
                "app/src/main.rs",
                r#"fn main() {
    println!("{}", include_str!(concat!(env!("OUT_DIR"), "/observed")));
}
"#,
            ),
            (
                "app/build.rs",
                r#"fn main() {
    let manifest = std::path::Path::new("Cargo.toml");
    println!("cargo::rerun-if-changed=Cargo.toml");
    let text = std::fs::read_to_string(manifest).unwrap();
    assert!(text.contains("name = \"app\""));
    let stamp = std::fs::metadata(manifest).unwrap().modified().unwrap();
    assert!(std::fs::symlink_metadata("../Cargo.lock").unwrap().is_file());
    let lock = std::fs::File::open("../Cargo.lock").unwrap();
    assert!(lock.metadata().unwrap().len() > 0);
    let out = std::env::var("OUT_DIR").unwrap();
    let seconds = stamp.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    std::fs::write(std::path::Path::new(&out).join("observed"), format!("{seconds} {out}")).unwrap();
}
"#,
            ),
        ],
    );
    let build = || {
        let output = run(&["build", "--locked", "--format", "json"]);
        assert_eq!(output.status.code(), Some(0));
        compiled(&String::from_utf8(output.stdout).unwrap())
    };
    let program = || {
        let binary = scratch
            .0
            .join("ws/target/debug")
            .join(format!("app{}", std::env::consts::EXE_SUFFIX));
        let output = Command::new(binary).output().unwrap();
        assert_eq!(output.status.code(), Some(0));
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(build(), ["app", "build-script-build", "build-script-build"]);
    let first = program();
    assert_eq!(build(), Vec::<String>::new());
    assert_eq!(program(), first);

    let cargo = fs::read_dir(scratch.0.join("store/views-v1"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join("cargo"))
        .find(|dir| dir.is_dir())
        .unwrap();
    let manifest = cargo.join("app%2FCargo.toml");
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    let set_time = |path: &Path, stamp| {
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(stamp).unwrap();
    };
    let permissions = fs::metadata(&manifest).unwrap().permissions();
    let writable = fs::metadata(scratch.0.join("ws/Cargo.toml")).unwrap().permissions();
    fs::set_permissions(&manifest, writable).unwrap();
    set_time(&manifest, time);
    fs::set_permissions(&manifest, permissions).unwrap();
    assert_eq!(build(), ["app", "build-script-build"]);
    assert!(program().starts_with("1600000000 "));

    let lock = cargo.join("Cargo.lock");
    let old = cargo.join("previous");
    fs::rename(&lock, &old).unwrap();
    let saved = fs::metadata(&old).unwrap();
    fs::write(&lock, fs::read(&old).unwrap()).unwrap();
    set_time(&lock, saved.modified().unwrap());
    fs::set_permissions(&lock, saved.permissions()).unwrap();
    assert_eq!(build(), ["app", "build-script-build"]);
    assert_eq!(build(), Vec::<String>::new());

    // A store cleanup can remove the entire view. Publication must replace the earlier missing lookup.
    fs::rename(cargo.parent().unwrap(), scratch.0.join("old-view")).unwrap();
    assert_eq!(build(), ["app", "build-script-build"]);
    assert_eq!(build(), Vec::<String>::new());
}

/// Cargo unifies dependency features across selected members. An active workspace policy also includes unselected members.
/// Compiling the default member with another member's feature changes the program's output.
#[test]
fn an_import_preserves_the_members_that_enable_a_dependency_feature() {
    for (scope, config, selected) in [
        ("selected", "", "false"),
        ("disabled", "[resolver]\nfeature-unification = 'workspace'\n", "false"),
        (
            "workspace",
            "[unstable]\nfeature-unification = true\n[resolver]\nfeature-unification = 'workspace'\n",
            "true",
        ),
    ] {
        let scratch = Scratch::new(&format!("import-features-{scope}"));
        let run = imported(
            &scratch,
            &[
                (
                    "Cargo.toml",
                    "[workspace]\nmembers=['app','tools']\ndefault-members=['app']\nexclude=['shared']\nresolver='2'\n",
                ),
                (".cargo/config.toml", config),
                (
                    "app/Cargo.toml",
                    "[package]\nname='app'\nversion='0.1.0'\nedition='2021'\n[dependencies]\nshared.path='../shared'\n",
                ),
                ("app/src/main.rs", "fn main() { println!(\"{}\", shared::WIDE); }"),
                (
                    "tools/Cargo.toml",
                    "[package]\nname='tools'\nversion='0.1.0'\nedition='2021'\n[dependencies]\nshared={path='../shared', features=['wide']}\n",
                ),
                ("tools/src/lib.rs", "pub use shared::WIDE;"),
                (
                    "shared/Cargo.toml",
                    "[package]\nname='shared'\nversion='0.1.0'\nedition='2021'\n[features]\nwide=[]\n",
                ),
                ("shared/src/lib.rs", "pub const WIDE: bool = cfg!(feature = \"wide\");"),
            ],
        );
        let narrow = run(&["run", "-p", "app"]);
        assert_eq!(narrow.status.code(), Some(0));
        assert_eq!(String::from_utf8(narrow.stdout).unwrap().trim(), selected);
        assert_eq!(run(&["build", "--workspace"]).status.code(), Some(0));
        let binary = scratch
            .0
            .join("ws/target/debug")
            .join(format!("app{}", std::env::consts::EXE_SUFFIX));
        let whole = Command::new(binary).output().unwrap();
        assert_eq!(whole.status.code(), Some(0));
        assert_eq!(String::from_utf8(whole.stdout).unwrap().trim(), "true");
    }
}

/// An import keeps implicit development and test debug levels and explicit package overrides.
/// Each selected Cargo supplies the expected rustc arguments before import replaces its manifest.
#[test]
fn imported_debug_levels_match_the_selected_cargo() {
    let (_, old) = old_rustc();
    for (case, sysroot) in [
        ("pinned", pinned::sysroot()),
        ("old", old.as_str()),
        ("source", pinned::sysroot()),
    ] {
        let scratch = Scratch::new(&format!("import-debug-{case}"));
        let ws = scratch.0.join("ws");
        scratch.write(
            "ws/Cargo.toml",
            "[workspace]\n[package]\nname='app'\nversion='0.1.0'\nedition='2021'\n\
            [dependencies]\nimplicit.path='../implicit'\ntuned.path='../tuned'\n[profile.dev.package.tuned]\ndebug=1\n",
        );
        scratch.write("ws/src/lib.rs", "pub use {implicit, tuned};");
        for dep in ["implicit", "tuned"] {
            scratch.write(
                &format!("{dep}/Cargo.toml"),
                &format!("[package]\nname='{dep}'\nversion='0.1.0'\nedition='2021'\n"),
            );
            scratch.write(&format!("{dep}/src/lib.rs"), "pub struct Value;");
        }
        let debug = |args: &[&str]| match args.iter().filter_map(|arg| arg.strip_prefix("debuginfo=")).next_back() {
            Some("full" | "2") => "full",
            Some("limited" | "1") => "limited",
            Some("line-tables-only") => "line-tables-only",
            other => panic!("unexpected debug argument {other:?} in {args:?}"),
        };
        let mut expected = Vec::new();
        for (profile, args) in [("dev", &["build"][..]), ("test", &["test", "--no-run"][..])] {
            let output = cargo::selected(&ws, &scratch.0.join("home"), Path::new(sysroot))
                .args(args)
                .args(["--offline", "--verbose", "--target-dir"])
                .arg(scratch.0.join(profile))
                .output()
                .unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert!(output.status.success(), "{stderr}");
            let mut levels = Vec::new();
            for name in ["app", "implicit", "tuned"] {
                let command = stderr
                    .lines()
                    .find(|line| line.contains(&format!("--crate-name {name} ")))
                    .unwrap();
                levels.push(debug(&command.split_ascii_whitespace().collect::<Vec<_>>()));
            }
            expected.push((profile, levels));
        }
        let sr = |args: &[&str]| {
            scratch
                .command(&["--set", &format!("toolchains.stable={sysroot}")])
                .args(args)
                .current_dir(&ws)
                .output()
                .unwrap()
        };
        let imported = if case == "source" {
            scratch.write("ws/rust-toolchain.toml", &format!("[toolchain]\npath={sysroot:?}\n"));
            scratch.command(&["import"]).current_dir(&ws).output().unwrap()
        } else {
            sr(&["import"])
        };
        assert!(
            imported.status.success(),
            "{}",
            String::from_utf8_lossy(&imported.stderr)
        );
        for (profile, levels) in expected {
            let plan = sr(&["build", "--profile", profile, "--plan", "--format", "json"]);
            let stdout = String::from_utf8(plan.stdout).unwrap();
            assert!(plan.status.success(), "{stdout}");
            let actions: Vec<_> = records(&stdout, "action").into_iter().map(Json::parse).collect();
            let actual = ["app", "implicit", "tuned"].map(|name| {
                let args = actions
                    .iter()
                    .map(|action| action.get("args").texts())
                    .find(|args| args.starts_with(&["--crate-name", name]))
                    .unwrap();
                debug(&args)
            });
            assert_eq!(actual.as_slice(), levels, "{case} {profile}");
        }
    }
}

/// Contract: an import keeps the split debug layout of each Cargo profile, and a crate that is both a build and a
/// normal dependency compiles as often as Cargo compiles it. A `build-override` that restates the layout of its profile
/// adds nothing, so the host compile of the crate is that of its target compile. A `build-override` with another layout
/// keeps it, so the two compiles differ. Catches an import that writes the restated layout again: the host compile then
/// has a second flag and a unit ID of its own, so the crate compiles twice. Oracle: the compiles of `dep` in
/// `cargo build --verbose`: one, then two. The plan gives them as the distinct `-C metadata` values of `dep`.
#[test]
fn a_restated_split_layout_keeps_one_compile_of_a_build_and_normal_dependency() {
    let sysroot = pinned::sysroot();
    for host in ["unpacked", "packed"] {
        let scratch = Scratch::new(&format!("import-split-{host}"));
        let ws = scratch.0.join("ws");
        scratch.write(
            "ws/Cargo.toml",
            &format!(
                "[workspace]\n[package]\nname='app'\nversion='0.1.0'\nedition='2021'\n\
                 [dependencies]\ndep.path='../dep'\n[build-dependencies]\ndep.path='../dep'\n\
                 [profile.dev]\nsplit-debuginfo='unpacked'\n[profile.dev.build-override]\nsplit-debuginfo='{host}'\n"
            ),
        );
        scratch.write("ws/src/main.rs", "fn main() {\n    let _ = dep::one();\n}\n");
        scratch.write("ws/build.rs", "fn main() {\n    let _ = dep::one();\n}\n");
        scratch.write(
            "dep/Cargo.toml",
            "[package]\nname='dep'\nversion='0.1.0'\nedition='2021'\n",
        );
        scratch.write("dep/src/lib.rs", "pub fn one() -> u8 {\n    1\n}\n");
        let output = cargo::selected(&ws, &scratch.0.join("home"), Path::new(sysroot))
            .args(["build", "--offline", "--verbose", "--target-dir"])
            .arg(scratch.0.join("cargo"))
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{stderr}");
        let cargo = stderr.lines().filter(|line| line.contains("--crate-name dep ")).count();
        let sr = |args: &[&str]| {
            (scratch.command(&["--set", &format!("toolchains.stable={sysroot}")]))
                .args(args)
                .current_dir(&ws)
                .output()
                .unwrap()
        };
        let imported = sr(&["import"]);
        assert!(
            imported.status.success(),
            "{}",
            String::from_utf8_lossy(&imported.stderr)
        );
        let plan = sr(&["build", "--plan", "--format", "json"]);
        let stdout = String::from_utf8(plan.stdout).unwrap();
        assert!(plan.status.success(), "{stdout}");
        let actions: Vec<_> = records(&stdout, "action").into_iter().map(Json::parse).collect();
        let mut compiles: Vec<&str> = (actions.iter())
            .map(|action| action.get("args").texts())
            .filter(|args| args.starts_with(&["--crate-name", "dep"]))
            .filter_map(|args| args.iter().find_map(|arg| arg.strip_prefix("metadata=")))
            .collect();
        compiles.sort_unstable();
        compiles.dedup();
        let expected = if host == "packed" { 2 } else { 1 };
        assert_eq!((compiles.len(), cargo), (expected, expected), "{host}");
    }
}

/// A Cargo profile applies its split debug layout only when the selected compiler supports it for the unit.
/// On stable MSVC, an unconditional unpacked flag prevents every crate from compiling. The compiler lists packed
/// as its only layout. The build script uses the host layout when the library targets Windows.
#[test]
fn an_imported_split_layout_uses_the_compiler_of_each_target() {
    let (_, sysroot) = old_rustc();
    let scratch = Scratch::new("import-split-target");
    let ws = scratch.0.join("ws");
    scratch.write(
        "ws/Cargo.toml",
        "[workspace]\n[package]\nname='app'\nversion='0.1.0'\nedition='2021'\n\
         [profile.dev]\nsplit-debuginfo='unpacked'\n[profile.dev.build-override]\ndebug=true\nsplit-debuginfo='packed'\n",
    );
    scratch.write("ws/src/lib.rs", "pub const VALUE: u8 = 42;\n");
    scratch.write("ws/build.rs", "fn main() {}\n");
    let sr = |args: &[&str]| {
        let output = scratch
            .command(&["--set", &format!("toolchains.stable={sysroot}")])
            .args(args)
            .current_dir(&ws)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    };
    sr(&["import"]);
    for (target, expected) in [
        ("x86_64-pc-windows-msvc", None),
        ("x86_64-unknown-linux-gnu", Some("unpacked")),
    ] {
        let plan = sr(&["build", "--plan", "--format", "json", "--target", target]);
        let actions: Vec<_> = records(&plan, "action").into_iter().map(Json::parse).collect();
        for (krate, layout) in [("app", expected), ("build_script_build", Some("packed"))] {
            let args = actions
                .iter()
                .map(|action| action.get("args").texts())
                .find(|args| args.starts_with(&["--crate-name", krate]))
                .unwrap();
            let layouts: Vec<_> = args
                .iter()
                .filter_map(|arg| arg.trim_start_matches("-C").strip_prefix("split-debuginfo="))
                .collect();
            assert_eq!(layouts, layout.as_slice(), "{target} {krate}: {args:?}");
        }
    }
    #[cfg(windows)]
    sr(&["build", "--target", "x86_64-pc-windows-msvc"]);
}

/// An imported Mac build script gets the same C and C++ search paths as Cargo for each invocation.
/// The system drivers supply the oracle, including when the caller sets an SDK or excludes standard headers.
/// The driver prints its arguments even when this machine has no local header directory.
#[cfg(target_os = "macos")]
#[test]
fn a_mac_build_script_searches_the_same_headers_as_cargo() {
    let scratch = Scratch::new("apple-headers");
    let ws = scratch.0.join("ws");
    let includes = scratch.0.join("headers with spaces");
    fs::create_dir(&includes).unwrap();
    fs::write(includes.join("probe.h"), "#define PROBE 42\n").unwrap();
    scratch.write(
        "ws/probe.c",
        "#include <stdio.h>\n#include <probe.h>\n_Static_assert(PROBE == 42, \"header\");\n",
    );
    scratch.write(
        "ws/Cargo.toml",
        "[workspace]\n[package]\nname='probe'\nversion='0.1.0'\nedition='2021'\n",
    );
    scratch.write(
        "ws/src/main.rs",
        r#"fn main() { print!("{}", include_str!(concat!(env!("OUT_DIR"), "/search"))); }"#,
    );
    let sdk = Command::new("/usr/bin/xcrun")
        .args(["--sdk", "macosx", "--show-sdk-path"])
        .output()
        .unwrap();
    assert!(sdk.status.success());
    let sdk = String::from_utf8(sdk.stdout).unwrap();
    let script = r#"use std::{env, fs, path::Path, process::Command};
fn main() {
    let sdk = SDK;
    let target = env::var("TARGET").unwrap();
    let mut search = String::new();
    for (key, system, lang) in [("CC", "/usr/bin/cc", "c"), ("CXX", "/usr/bin/c++", "c++")] {
        let cc = env::var_os(format!("{key}_{target}")).unwrap_or_else(|| system.into());
        if key == "CC" {
            let compile = Command::new(&cc).args(["-fsyntax-only", "probe.c"]).output().unwrap();
            assert!(compile.status.success(), "{}", String::from_utf8_lossy(&compile.stderr));
        }
        for case in ["default", "by-name", "named-sdk", "explicit-env", "explicit-arg", "joined-arg", "no-headers", "no-system-headers"] {
            let mut command = Command::new(&cc);
            match case {
                "by-name" => {
                    let driver = Path::new(&cc);
                    command = Command::new(driver.file_name().unwrap());
                    command.env("PATH", driver.parent().unwrap());
                }
                "named-sdk" => { command.env("SDKROOT", "macosx"); }
                "explicit-env" => { command.env("SDKROOT", sdk); }
                "explicit-arg" => { command.args(["-isysroot", sdk]); }
                "joined-arg" => { command.arg(format!("--sysroot={sdk}")); }
                "no-headers" => { command.arg("-nostdinc"); }
                "no-system-headers" => { command.args(["-Xclang", "-nostdsysteminc"]); }
                _ => {}
            }
            let action = command.args(["-###", "-E", "-x", lang, "/dev/null"]).output().unwrap();
            let stderr = String::from_utf8(action.stderr).unwrap();
            assert!(action.status.success(), "{key} {case}: {stderr}");
            let args = stderr.lines().find(|line| line.contains("\"-cc1\"")).unwrap();
            let paths: Vec<_> = args.split('"').skip(1).step_by(2)
                .filter(|arg| arg.starts_with("-I") || arg.contains("/include") || arg.ends_with(".sdk")).collect();
            search.push_str(&format!("{key} {case} {paths:?}\n"));
        }
    }
    fs::write(Path::new(&env::var_os("OUT_DIR").unwrap()).join("search"), search).unwrap();
}"#;
    scratch.write(
        "ws/build.rs",
        &script.replace("let sdk = SDK;", &format!("let sdk = {:?};", sdk.trim())),
    );
    let sysroot = pinned::sysroot();
    let cargo = cargo::selected(&ws, &scratch.0.join("home"), Path::new(sysroot))
        .env("CPATH", &includes)
        .args(["run", "--offline", "--quiet"])
        .output()
        .unwrap();
    assert!(cargo.status.success(), "{}", String::from_utf8_lossy(&cargo.stderr));
    let sr = |args: &[&str]| {
        scratch
            .command(&["--set", &format!("toolchains.stable={sysroot}")])
            .env("CPATH", &includes)
            .args(args)
            .current_dir(&ws)
            .output()
            .unwrap()
    };
    let imported = sr(&["import"]);
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );
    let actual = sr(&["run"]);
    assert!(actual.status.success(), "{}", String::from_utf8_lossy(&actual.stderr));
    assert_eq!(
        String::from_utf8(actual.stdout).unwrap(),
        String::from_utf8(cargo.stdout).unwrap()
    );
}

/// An imported package observes Cargo's source name and manifest directory for each dependency.
/// An absolute dependency inside the workspace is a member, also when its path names the root by another spelling than
/// the host gives. An outside dependency observes its absolute source name.
/// The fixture supplies the expected absolute paths. Lowering one path relative to the wrong root changes the
/// program's output.
#[test]
fn imported_path_dependencies_observe_their_own_source_paths() {
    let scratch = Scratch::new("outside-source");
    let root = fs::canonicalize(&*scratch.0).unwrap();
    #[cfg(windows)]
    let root = PathBuf::from(root.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
    let inside = root.join("ws").join("inside");
    // The fixture names its directory through a link on macOS and by a short name on Windows. The host gives the root
    // by its real path on macOS and by the short name on Windows. So one of the two members has the other spelling.
    let spelled = scratch.0.join("ws").join("spelled");
    let outside = root.join("outside");
    let relative = root.join("relative");
    let app = format!(
        "[workspace]\n[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\n\
         inside = {{ path = {inside:?} }}\nspelled = {{ path = {spelled:?} }}\noutside = {{ path = {outside:?} }}\n\
         relative = {{ path = \"../relative\" }}\n"
    );
    for (name, dir) in [
        ("inside", "ws/inside"),
        ("spelled", "ws/spelled"),
        ("outside", "outside"),
        ("relative", "relative"),
    ] {
        scratch.write(
            &format!("{dir}/Cargo.toml"),
            &format!("[package]\nname = {name:?}\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
        );
        scratch.write(
            &format!("{dir}/src/lib.rs"),
            "pub const PATHS: (&str, &str) = (file!(), env!(\"CARGO_MANIFEST_DIR\"));\n",
        );
    }
    let main = "fn main() { for (file, dir) in [inside::PATHS, spelled::PATHS, outside::PATHS, relative::PATHS] { println!(\"{}\\n{}\", file, dir); } }";
    let sr = imported(&scratch, &[("Cargo.toml", &app), ("src/main.rs", main)]);
    let output = sr(&["run", "-p", "app"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let source = |dir: &Path| dir.join("src").join("lib.rs");
    let expected = [
        source(Path::new("inside")),
        inside,
        source(Path::new("spelled")),
        root.join("ws").join("spelled"),
        source(&outside),
        outside,
        source(&relative),
        relative,
    ];
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        expected.each_ref().map(|path| path.to_str().unwrap())
    );
    for member in ["inside", "spelled"] {
        assert!(
            scratch.0.join("ws").join(member).join("subrosa.toml").is_file(),
            "{member}"
        );
    }
}

/// Contract: `sr import` reads each manifest that Cargo builds. A private member with six keywords imports and checks,
/// and so does a publishable member whose keywords, categories, and home page a registry refuses. `sr package` applies
/// the rules of the registry: each such value is SR1003, which names the key and the package, and the command builds
/// nothing. Catches an import that refuses such a member with SR1003, and a rule of the registry that `sr package`
/// drops. Oracle: Cargo reads no publication key, and crates.io takes at most 5 keywords and categories, each of its
/// form, and an `http` or `https` URL. `public` breaks each rule once.
#[test]
fn an_import_reads_each_publication_key_that_cargo_builds() {
    let scratch = Scratch::new("import-keys");
    let package = |name: &str, keys: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{keys}")
    };
    let six = "keywords = [\"a\", \"b\", \"c\", \"d\", \"e\", \"two words\"]\n";
    let public = format!(
        "license = \"MIT\"\ndescription = \"A package.\"\npublish = true\n{six}categories = [\"Development \
         Tools\"]\nhomepage = \"example.com\"\n"
    );
    let sr = imported(
        &scratch,
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"private\", \"public\"]\nresolver = \"2\"\n",
            ),
            (
                "private/Cargo.toml",
                &package("private", &format!("publish = false\n{six}")),
            ),
            ("private/src/lib.rs", ""),
            ("public/Cargo.toml", &package("public", &public)),
            ("public/src/lib.rs", ""),
        ],
    );
    assert_eq!(sr(&["check"]).status.code(), Some(0));
    let packaged = sr(&["package", "-p", "public", "--list", "--format", "json"]);
    assert_eq!(
        (packaged.status.code(), coded(&packaged.stdout)),
        (
            Some(1),
            vec![
                "SR1003 `keywords` of `public` holds 6 entries, and a registry takes at most 5".to_owned(),
                "SR1003 `two words` cannot be in `keywords` of `public`: it has at most 20 ASCII letters, digits, `_`, \
                 `-`, and `+`, and starts with a letter"
                    .to_owned(),
                "SR1003 `Development Tools` cannot be in `categories` of `public`: a slug has lower-case ASCII \
                 letters, digits, and `-`, with `::` between two parts"
                    .to_owned(),
                "SR1003 `homepage` of `public` must be an `http` or `https` URL, found `example.com`".to_owned(),
            ]
        )
    );
}

/// Contract: `sr package` and `sr publish` refuse with SR4021 each package whose edition needs a newer rustc than its
/// `rust-version`. Cargo refuses its published manifest at load. The command then gives no archive, and `sr publish`
/// sends nothing. The rule holds for a member that the package of the request depends on, and for a package that takes
/// edition 2024 from no `edition`. A `rust-version` at the first release of its edition packages. A `rust-version` that
/// Cargo does not read, with a leading zero or a part above `u64::MAX`, is SR1003 at the read. Catches an archive that
/// no Cargo loads, a rule of one edition only, a refusal of the first release itself, a member of the closure that the
/// command does not check, and a `rust-version` that the read takes and the rule cannot read. Oracle: the pinned Cargo.
/// `cargo metadata` loads the same `edition` and `rust-version` for each pair that packages, and refuses each pair that
/// subrosa refuses. The first release of each edition comes from the Edition Guide: 1.31, 1.56, and 1.85. `top` depends
/// on `edge`, so a command that packages gives two archives. `--list` writes no archive, so no `edge-0.1.0.crate` in
/// `target/package/` and no change of the local registry show that nothing went out.
#[test]
fn a_package_with_an_edition_above_its_rust_version_does_not_package() {
    let scratch = Scratch::new("package-edition");
    let local = Registry::new(&scratch.0.join("registry"), "the token");
    let pin = pinned::channel();
    scratch.write(
        "subrosa.toml",
        &format!(
            "[workspace]\nmembers = [\"edge\", \"top\"]\n\n[toolchain]\nchannel = \"{pin}\"\n\n\
             [registries]\nlocal = {{ index = \"{}\" }}\n",
            local.index
        ),
    );
    let keys = "version = \"0.1.0\"\nlicense = \"MIT\"\ndescription = \"A package.\"\npublish = [\"local\"]\n";
    scratch.write(
        "top/subrosa.toml",
        &format!("[package]\nname = \"top\"\n{keys}\n[deps]\nedge = true\n"),
    );
    scratch.write("top/src/lib.rs", "pub fn two() -> u8 {\n    edge::one() + 1\n}\n");
    scratch.write("edge/src/lib.rs", "pub fn one() -> u8 {\n    1\n}\n");
    scratch.write("oracle/src/lib.rs", "");
    let refusal = |edition: &str, version: &str, first: &str| {
        format!("SR4021 edition `{edition}` of package `edge` needs rustc {first}, and its `rust-version` is {version}")
    };
    let unread = |version: &str| format!("SR1003 `rust-version` is a Rust release such as \"1.85\", found `{version}`");
    // The edition of `edge`, 2024 when it states none, its `rust-version`, and the refusal of subrosa: SR4021 when the
    // first release of the edition comes after the `rust-version`.
    let pairs = [
        (Some("2015"), "1.0", None),
        (Some("2018"), "1.30", Some(refusal("2018", "1.30", "1.31"))),
        (Some("2018"), "1.31", None),
        (Some("2021"), "1.55", Some(refusal("2021", "1.55", "1.56"))),
        (Some("2021"), "1.56", None),
        (Some("2024"), "1.84", Some(refusal("2024", "1.84", "1.85"))),
        (Some("2024"), "1.85", None),
        (Some("2024"), "1.084", Some(unread("1.084"))),
        (
            Some("2024"),
            "1.18446744073709551616",
            Some(unread("1.18446744073709551616")),
        ),
        (None, "1.84", Some(refusal("2024", "1.84", "1.85"))),
    ];
    for (edition, version, refused) in pairs {
        let stated = edition.map_or_else(String::new, |edition| format!("edition = \"{edition}\"\n"));
        scratch.write(
            "edge/subrosa.toml",
            &format!("[package]\nname = \"edge\"\n{stated}rust-version = \"{version}\"\n{keys}"),
        );
        let edition = edition.unwrap_or("2024");
        scratch.write(
            "oracle/Cargo.toml",
            &format!(
                "[package]\nname = \"edge\"\nversion = \"0.1.0\"\nedition = \"{edition}\"\nrust-version = \"{version}\"\n"
            ),
        );
        let cargo = cargo::consumer(&scratch.0.join("oracle"), &scratch.0.join("cargo-home"))
            .args(["metadata", "--no-deps", "--format-version", "1", "--offline"])
            .output()
            .unwrap();
        let listed = scratch.sr(&["package", "-p", "top", "--list", "--format", "json"]);
        let stdout = String::from_utf8_lossy(&listed.stdout);
        let archives: Vec<String> = (records(&stdout, "package").into_iter())
            .map(|record| Json::parse(record).get("name").text().to_owned())
            .collect();
        let packaged: &[&str] = if refused.is_none() { &["top", "edge"] } else { &[] };
        assert_eq!(
            (
                cargo.status.success(),
                listed.status.code(),
                coded(&listed.stdout),
                archives
            ),
            (
                refused.is_none(),
                Some(i32::from(refused.is_some())),
                refused.into_iter().collect::<Vec<String>>(),
                packaged.iter().map(|&name| name.to_owned()).collect()
            ),
            "edition {edition}, rust-version {version}: {}",
            String::from_utf8_lossy(&cargo.stderr)
        );
    }
    // The manifest of `edge` holds the last pair, which is a refusal.
    let mut publish = scratch.command(&["publish", "-p", "edge", "--registry", "local", "--format", "json"]);
    let published = publish
        .env("CARGO_REGISTRIES_LOCAL_TOKEN", "the token")
        .output()
        .unwrap();
    let archive = scratch.0.join("target/package/edge-0.1.0.crate");
    assert_eq!(
        (
            published.status.code(),
            coded(&published.stdout),
            local.changes(),
            archive.exists()
        ),
        (Some(1), vec![refusal("2024", "1.84", "1.85")], 0, false)
    );
}

/// Import preserves Cargo's default publication policy when a versioned member lacks registry metadata. A publishable
/// member keeps each feature. So does a member that no member depends on, and a member with a binary, and so does each
/// feature that their features enable: only the command line enables them, as `cargo test --features full` and
/// `cargo build --features systemd` do. `sr query invariants` lists each such feature as unverified in the row of
/// feature contexts of its package, with that reason (missing evidence stays unknown). A feature of a private member
/// that nothing can enable stays SR4019, a finding of that row, and the check passes when it goes. Catches a published
/// library that imports as private, so that SR4019 fails `sr check --all-contexts` for each of its features, a feature
/// of a test suite that fails the check, a feature of a binary that another member depends on, and a row that passes in
/// silence for a feature that only the command line enables. Oracle: Cargo publishes a package with no `publish`, and
/// the fixture by hand: only `suite`, which no member depends on, enables `fast` of `base`, through its own feature
/// `full`. Only `server`, which has a binary and which `sim` depends on, enables `slow` of `base`, through its own
/// feature `diag`. `lib` is publishable, and `sim` and `tool` have no feature, so their rows pass.
#[test]
fn an_imported_library_publishes_and_a_suite_keeps_its_features() {
    let scratch = Scratch::new("import-publish");
    let package = |name: &str, keys: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{keys}")
    };
    let suite =
        "publish = false\n\n[features]\nfull = [\"base/fast\"]\n\n[dependencies]\nbase = { path = \"../base\" }\n";
    let files: &[(&str, &str)] = &[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"lib\", \"base\", \"suite\", \"tool\", \"server\", \"sim\"]\nresolver = \"2\"\n",
        ),
        (
            "lib/Cargo.toml",
            &package(
                "lib",
                "license = \"MIT\"\ndescription = \"A library.\"\n\n[features]\nextra = []\n",
            ),
        ),
        ("lib/src/lib.rs", ""),
        (
            "base/Cargo.toml",
            &package(
                "base",
                "publish = false\n\n[features]\nfast = []\nslow = []\ndead = []\n",
            ),
        ),
        ("base/src/lib.rs", "pub fn id() -> u8 {\n    1\n}\n"),
        ("suite/Cargo.toml", &package("suite", suite)),
        ("suite/src/lib.rs", "pub fn id() -> u8 {\n    base::id()\n}\n"),
        ("tool/Cargo.toml", &package("tool", "")),
        ("tool/src/main.rs", "fn main() {}\n"),
        (
            "server/Cargo.toml",
            &package(
                "server",
                "publish = false\n\n[features]\ndiag = [\"base/slow\"]\n\n[dependencies]\nbase = { path = \"../base\" }\n",
            ),
        ),
        ("server/src/lib.rs", "pub fn id() -> u8 {\n    base::id()\n}\n"),
        ("server/src/main.rs", "fn main() {\n    let _ = server::id();\n}\n"),
        (
            "sim/Cargo.toml",
            &package(
                "sim",
                "publish = false\n\n[dependencies]\nserver = { path = \"../server\" }\n",
            ),
        ),
        ("sim/src/lib.rs", "pub fn id() -> u8 {\n    server::id()\n}\n"),
    ];
    let sr = imported(&scratch, files);
    let publish = |dir: &str| {
        let manifest = fs::read_to_string(scratch.0.join(format!("ws/{dir}/subrosa.toml"))).unwrap();
        (manifest.lines())
            .find(|line| line.starts_with("publish = "))
            .map(str::to_owned)
    };
    assert_eq!(
        ["lib", "tool"].map(publish),
        [Some("publish = true".to_owned()), Some("publish = true".to_owned())]
    );
    let exported = fs::read_to_string(scratch.0.join("ws/tool/Cargo.toml")).unwrap();
    assert!(exported.lines().any(|line| line == "publish = true"), "{exported}");
    for command in ["package", "publish"] {
        let refused = sr(&[command, "-p", "tool", "--registry", "example", "--format", "json"]);
        assert_eq!(
            (refused.status.code(), coded(&refused.stdout)),
            (
                Some(1),
                vec![
                    "SR1004 publication of `tool` requires license or license-file".to_owned(),
                    "SR1004 publication of `tool` requires description".to_owned(),
                ]
            )
        );
    }
    let check = || coded(&sr(&["check", "--all-contexts", "--format", "json"]).stdout);
    let unused = "SR4019 feature `dead` of private package `base` is unused in every required context";
    assert_eq!(check(), [unused]);
    // The package, the result, the findings, and the missing work of the row of feature contexts of each package.
    let rows = || {
        let output = sr(&["query", "invariants", "--format", "json"]);
        assert_eq!(output.status.code(), Some(0));
        let stdout = String::from_utf8(output.stdout).unwrap();
        (records(&stdout, "invariant").into_iter().map(Json::parse))
            .filter(|row| row.get("invariant").text() == "feature-contexts")
            .map(|row| {
                let findings: Vec<String> = (row.get("findings").items().iter())
                    .map(|finding| format!("{} ({})", finding.get("message").text(), finding.get("fix").text()))
                    .collect();
                let (package, result) = (row.get("package").text(), row.get("result").text());
                format!("{package} {result} {findings:?} {:?}", row.get("missing").texts())
            })
            .collect::<Vec<_>>()
    };
    let line = |feature: &str| format!("feature `{feature}`: only the command line enables it");
    let (passed, server, suite) = (
        ["lib", "sim", "tool"].map(|package| format!("{package} passed [] []")),
        format!("server unverified [] {:?}", [line("diag")]),
        format!("suite unverified [] {:?}", [line("full")]),
    );
    let fix = "remove the feature, or add it to the feature policy of the package";
    let dead = [format!(
        "feature `dead` of private package `base` is unused in every required context ({fix})"
    )];
    let base = format!("base violated {dead:?} {:?}", [line("fast"), line("slow")]);
    let wanted = [&base, &passed[0], &server, &passed[1], &suite, &passed[2]].map(String::as_str);
    assert_eq!(rows(), wanted);
    scratch.write(
        "ws/base/subrosa.toml",
        &fs::read_to_string(scratch.0.join("ws/base/subrosa.toml"))
            .unwrap()
            .replace("dead = []\n", ""),
    );
    assert_eq!(check(), Vec::<String>::new());
    let base = format!("base unverified [] {:?}", [line("fast"), line("slow")]);
    let wanted = [&base, &passed[0], &server, &passed[1], &suite, &passed[2]].map(String::as_str);
    assert_eq!(rows(), wanted);
}

/// Contract: the unused-dependency check judges each entry by the crates that the entry itself links. A link of its
/// alias that another entry makes gives it no consumer, and neither does a crate where its condition cannot hold or
/// where no feature enables it. An entry of a package whose library takes `_` for `-` keeps its consumers. A package
/// with a feature that its required contexts never enable, or never disable, leaves each entry with no use unverified,
/// because code under that feature can use it: a SR4016 warning names those features, and the check passes, and the
/// invariant stays unverified. A package with no such feature keeps SR4017, which names the entry of its own table.
/// Catches a SR4016 error for an entry that no required crate receives, also an optional entry that only a feature
/// enables, a SR4017 for an entry that only `not(feature = "std")` uses, and a SR4017 for each `[deps]` entry of an
/// alias that only `[test-deps]` gives the tests. Oracle: the fixture by hand. The library of `my-dep` is `my_dep`, as
/// each manifest on crates.io names it. Only `[test-deps]` gives the tests of `subject` the library `helper`, and they
/// use none of it. No test target has `target_os = "none"`.
#[test]
fn an_unused_dependency_needs_each_crate_that_its_entry_links() {
    let scratch = Scratch::new("own-links");
    scratch.root(&["subject", "gated", "helper"], "");
    scratch.write(
        "vendor/my-dep/Cargo.toml",
        "[package]\nname = \"my-dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\nname = \"my_dep\"\n\
         path = \"src/lib.rs\"\n",
    );
    scratch.write("vendor/my-dep/src/lib.rs", "pub fn id() -> u8 {\n    1\n}\n");
    scratch.write("helper/subrosa.toml", "[package]\nname = \"helper\"\n");
    scratch.write("helper/src/lib.rs", "pub fn id() -> u8 {\n    2\n}\n");
    scratch.write(
        "subject/subrosa.toml",
        "[package]\nname = \"subject\"\n\n[deps]\nmy-dep = { path = \"../vendor/my-dep\" }\n\
         helper = { when = \"cfg(target_os = \\\"none\\\")\" }\n\n[test-deps]\nhelper = true\n\n\
         [crates.subject]\nkind = \"lib\"\ndoctest = false\n",
    );
    scratch.write("subject/src/lib.rs", "pub fn id() -> u8 {\n    my_dep::id()\n}\n");
    scratch.write(
        "subject/tests/main.rs",
        "#[test]\nfn one() {\n    assert_eq!(subject::id(), 1);\n}\n",
    );
    scratch.write(
        "gated/subrosa.toml",
        "[package]\nname = \"gated\"\n\n[deps]\nmy-dep = { path = \"../vendor/my-dep\", optional = true }\n\
         helper = true\n\n[features]\ndefault = [\"std\"]\nstd = []\nfast = [\"dep:my-dep\"]\n",
    );
    scratch.write(
        "gated/src/lib.rs",
        "#[cfg(feature = \"fast\")]\npub fn fast() -> u8 {\n    my_dep::id()\n}\n\n\
         #[cfg(not(feature = \"std\"))]\npub fn bare() -> u8 {\n    helper::id()\n}\n",
    );
    // The exit status, then the code, the severity, the message, and the notes of each finding.
    let check = |package: &str| {
        let output = scratch.sr(&["check", "--all-contexts", "-p", package, "--format", "json"]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let findings: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .filter(|record| matches!(record.get("code").text(), "SR4016" | "SR4017"))
            .map(|record| {
                format!(
                    "{} {} {} {:?}",
                    record.get("code").text(),
                    record.get("severity").text(),
                    record.get("message").text(),
                    record.get("notes").texts()
                )
            })
            .collect();
        (output.status.code(), findings)
    };
    let tests = ["lib", "test"].map(|kind| {
        format!("crate `subject` ({kind}, harness true) confirms unused alias `helper` in context `subject: default`")
    });
    assert_eq!(
        check("subject"),
        (
            Some(1),
            vec![
                format!(
                    "SR4017 error dependency `helper` of package `subject` is unused in every required context {:?}",
                    ["the entry is `helper` in `[test-deps]`", &tests[0], &tests[1]]
                ),
                format!(
                    "SR4016 warning the required contexts of package `subject` leave conditional dependencies \
                     unverified {:?}",
                    [
                        "no required context meets the condition of these entries",
                        "the entry is `helper` in `[deps]`, when `cfg(target_os = \"none\")`"
                    ]
                ),
            ]
        )
    );
    assert_eq!(
        check("gated"),
        (
            Some(0),
            vec![format!(
                "SR4016 warning the feature policy of package `gated` leaves dependencies unverified {:?}",
                [
                    "no required context enables `fast`",
                    "each required context enables `std`",
                    "the entry is `my-dep` in `[deps]`",
                    "the entry is `helper` in `[deps]`"
                ]
            )]
        )
    );
    let query = scratch.sr(&["query", "invariants", "-p", "gated", "--format", "json"]);
    assert_eq!(
        unused(&String::from_utf8_lossy(&query.stdout)),
        [
            r#"{"type":"invariant","invariant":"unused-dependencies","package":"gated","level":null,"result":"unverified","unused":[],"feature-only":[],"fuzz-only":[],"doctests-only":[],"unmet-condition":[],"source-attribute":[],"nightly-only":[],"outside-policy":[{"table":"deps","crate":null,"when":null,"alias":"my-dep"},{"table":"deps","crate":null,"when":null,"alias":"helper"}],"named-in-source":[],"missing":[],"allowed":[],"stale":[]}"#
        ]
    );
}

/// Contract: `sr check --msrv` checks each feature context of each package that states `rust-version` with that exact
/// stable rustc. A context takes the crates that users build, in check mode, and binds each edge in the solution
/// `msrv <bound>`: `alpha 1.0.0`, where `default` takes `alpha 1.1.0`, which rustc 1.78 rejects. A build edge compiles
/// for the host with the same compiler, and the `RUSTC` of a build script is that compiler. A feature context keeps its
/// feature, and only a member that it reaches must meet its minimum: a newer member behind an optional edge is SR4020,
/// before compilation. A path package outside the workspace reaches a member, which the bound binds. A context with no
/// toolchain of its release is SR2001, a local toolchain of another release is SR2006, and a promise that does not hold
/// is SR6014. An edition that the minimum compiler does not read is SR4021, before each context. A failed context keeps
/// the results of the others, and a repeat of an unchanged context starts no compiler. Catches a check with the build
/// compiler, a binding of `default`, a test crate in the context, a build edge outside it, a lost feature, a newer
/// compiler that passes for the minimum, a member that breaks the promise in silence, a member behind a path package
/// left unsolved, a compile that fails with no diagnostic on an edition of a newer compiler, and a failure that
/// discards the result of another context. Oracle: rustc 1.78.0 itself, which rejects the inline `const` blocks of 1.79
/// with E0658, its commit from `rustup`, the first release of each edition in the Edition Guide (2024: 1.85), and the
/// fixture by hand.
#[test]
fn an_msrv_check_uses_the_exact_minimum_compiler_and_its_solution() {
    let (release, sysroot) = old_rustc();
    // The release and the commit that `rustc -vV` gives. The build script of `app` requires the commit of the old
    // compiler of its `RUSTC`.
    let identity = |rustc: &mut Command| {
        let text = String::from_utf8(rustc.arg("-vV").output().unwrap().stdout).unwrap();
        let field = |key: &str| {
            (text.lines())
                .find_map(|line| line.strip_prefix(key))
                .unwrap()
                .to_owned()
        };
        (field("release: "), field("commit-hash: "))
    };
    let (_, commit) = identity(Command::new("rustup").args(["run", release, "rustc"]));
    let rustc = format!("rustc{}", std::env::consts::EXE_SUFFIX);
    let (newer, _) = identity(&mut Command::new(Path::new(pinned::sysroot()).join("bin").join(rustc)));
    let scratch = Scratch::new("msrv-check");
    fs::remove_file(scratch.0.join("app/src/main.rs")).unwrap();
    let pin = pinned::channel();
    scratch.root(&["app", "base", "gen", "solo", "high"], "");
    let package = |name: &str, more: &str, lib: &str| {
        scratch.write(
            &format!("{name}/subrosa.toml"),
            &format!("[package]\nname = \"{name}\"\nedition = \"2021\"\n{more}"),
        );
        scratch.write(&format!("{name}/src/lib.rs"), lib);
    };
    package(
        "app",
        "rust-version = \"1.78\"\n\n[deps]\nbase = true\nalpha = \"1\"\n\n[build-deps]\ngen = true\n",
        "pub fn sum() -> u32 {\n    base::id() + alpha::V\n}\n",
    );
    scratch.write(
        "app/build.rs",
        &format!("fn main() {{\n    gen::expect(\"{commit}\");\n}}\n"),
    );
    scratch.write(
        "app/tests/it.rs",
        "#[test]\nfn sums() {\n    assert_eq!(app::sum(), 2);\n}\n",
    );
    package("base", "", "pub fn id() -> u32 {\n    1\n}\n");
    let expect = "pub fn expect(commit: &str) {\n    let rustc = std::env::var(\"RUSTC\").unwrap();\n    \
                  let out = std::process::Command::new(rustc).arg(\"-vV\").output().unwrap();\n    \
                  std::io::Write::write_all(&mut std::io::stderr(), &out.stdout).unwrap();\n    \
                  let line = String::from(\"commit-hash: \") + commit + \"\\n\";\n    \
                  assert!(String::from_utf8(out.stdout).unwrap().contains(&line), \"another compiler\");\n}\n";
    package("gen", "", expect);
    package(
        "solo",
        "rust-version = \"1.78\"\n\n[deps]\nhigh = { optional = true }\n\n[features]\nextra = [\"dep:high\"]\n\n\
         [policy]\nfeatures = \"each\"\n",
        "pub fn one() -> u8 {\n    1\n}\n",
    );
    package("high", "rust-version = \"1.79\"\n", "pub fn one() -> u8 {\n    1\n}\n");
    // `alpha 1.1.0` needs rustc 1.80, and its inline `const` block is new in 1.79.
    let index = |version: &str, digit: char, rust: &str| {
        format!(
            "{{\"name\":\"alpha\",\"vers\":\"{version}\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\
             \"yanked\":false,\"rust_version\":\"{rust}\",\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            digit.to_string().repeat(64)
        )
    };
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    scratch.write(
        "registry/al/ph/alpha",
        &(index("1.0.0", '7', "1.70") + &index("1.1.0", '8', "1.80")),
    );
    for (version, digit, rust, value) in [("1.0.0", '7', "1.70", "1"), ("1.1.0", '8', "1.80", "const { 1 }")] {
        let tree = format!("store/src-v1/alpha-{version}-{}", digit.to_string().repeat(32));
        scratch.write(
            &format!("{tree}/Cargo.toml"),
            &format!(
                "[package]\nname = \"alpha\"\nversion = \"{version}\"\nedition = \"2021\"\nrust-version = \"{rust}\"\n"
            ),
        );
        scratch.write(&format!("{tree}/src/lib.rs"), &format!("pub const V: u32 = {value};\n"));
    }
    let index = format!("index={}", scratch.0.join("registry").display());
    let local = format!("toolchains.{release}={sysroot}");
    let trace = scratch.0.join("msrv.trace.json");
    // Each context, each unit of its plan, the code, the message, and the notes of each coded error, the message of
    // each compiler error, and the work of each check, in order.
    let run = |args: &[&str], toolchain: &str| {
        let common = [
            "--format",
            "json",
            "--set",
            index.as_str(),
            "--set",
            toolchain,
            "--trace",
            trace.to_str().unwrap(),
        ];
        let output = scratch.sr(&[args, &common].concat());
        let mut seen = Vec::new();
        for record in String::from_utf8(output.stdout).unwrap().lines().map(Json::parse) {
            let message = record.get("message");
            seen.push(match (record.get("type").text(), record.get("code").text()) {
                ("context", _) => format!(
                    "context {} {} msrv {}",
                    record.get("package").text(),
                    record.get("policy").text(),
                    record.get("msrv").text(),
                ),
                ("unit", _) => format!(
                    "unit {} {} {}",
                    record.get("package").text(),
                    record.get("kind").text(),
                    record.get("role").text()
                ),
                ("diagnostic", "") if message.get("level").text() == "error" => {
                    format!("rustc {}", message.get("message").text())
                }
                ("diagnostic", "") => continue,
                ("diagnostic", code) => {
                    format!("{code} {} [{}]", message.text(), record.get("notes").texts().join("; "))
                }
                ("build", _) => format!("{:?} compiled", record.get("compiled")),
                _ => continue,
            });
        }
        (output.status.code(), seen)
    };
    let compilers = || {
        let trace = fs::read_to_string(&trace).unwrap();
        (["rustc", "rustc.exe"].into_iter())
            .filter(|name| trace.contains(&format!("\"name\":\"{name}\",\"cat\":\"process\"")))
            .count()
    };
    let lines = |lines: &[&str]| lines.iter().map(|line| (*line).to_owned()).collect::<Vec<String>>();
    let label = |context: &str, bound: &str| format!("in context `{context} (msrv {bound})`");

    // The plan of `app` holds its library, `base`, `alpha` of the solution, and its build script with `gen` for the
    // host. It holds no test crate.
    let (code, mut plan) = run(&["check", "--msrv", "--plan", "-p", "app"], &local);
    plan[1..].sort();
    assert_eq!(
        (code, plan),
        (
            Some(0),
            lines(&[
                "context app default msrv 1.78.0",
                "unit alpha lib target",
                "unit app build host",
                "unit app lib target",
                "unit base lib target",
                "unit gen lib host",
            ])
        )
    );
    // The bound 1.78 reaches `base` and `gen` through `app`, and `high` through the optional edge of `solo`.
    let tail = format!(
        "\n[solution.\"msrv 1.78.0\"]\n\n[solution.\"msrv 1.78.0\".\"alpha 1\"]\nversion = \"1.0.0\"\nsha256 = \"{}\"\n\n\
         [solution.\"msrv 1.79.0\"]\n\n[bindings.\"msrv 1.78.0\"]\napp = [\n \"alpha\",\n]\nbase = []\ngen = []\n\
         high = []\nsolo = []\n\n[bindings.\"msrv 1.79.0\"]\nhigh = []\n",
        "7".repeat(64)
    );
    let lock = fs::read_to_string(scratch.0.join("subrosa.lock")).unwrap();
    assert!(lock.ends_with(&tail), "{lock}");

    let (code, seen) = run(&["check", "--msrv"], &local);
    let above = format!(
        "SR4020 `high` needs Rust 1.79.0, and the context checks with rustc 1.78.0 [{}]",
        label("solo: feature:extra", "1.78.0")
    );
    let missing = format!(
        "SR2001 no toolchain for `rust-version` 1.79.0 [`subrosa.lock` records no toolchain of the release, and no machine \
         key names a local toolchain; {}]",
        label("high: default", "1.79.0")
    );
    assert_eq!(
        (code, seen),
        (
            Some(1),
            lines(&[
                "context app default msrv 1.78.0",
                "Number(6) compiled",
                "context high default msrv 1.79.0",
                &missing,
                "context solo none msrv 1.78.0",
                "Number(1) compiled",
                "context solo feature:extra msrv 1.78.0",
                &above,
            ])
        )
    );

    // The build compiler checks `base` and `gen`. The minimum compiler rejects each of them, in the target and in the
    // host role, and the context of `solo` keeps its result.
    scratch.write("base/src/lib.rs", "pub fn id() -> u32 {\n    const { 1 }\n}\n");
    scratch.write(
        "gen/src/lib.rs",
        &format!("{expect}\npub const ONE: u32 = const {{ 1 }};\n"),
    );
    let built = scratch.sr(&["check", "-p", "base", "-p", "gen", "--set", &index]);
    assert_eq!(built.status.code(), Some(0));
    let (code, seen) = run(&["check", "--msrv", "-p", "app", "-p", "solo"], &local);
    let rejected = "rustc inline-const is experimental";
    assert_eq!(
        (code, seen.iter().filter(|line| *line == rejected).count()),
        (Some(1), 2),
        "{seen:?}"
    );
    let warm = lines(&[
        "context solo none msrv 1.78.0",
        "Number(0) compiled",
        "context solo feature:extra msrv 1.78.0",
        &above,
    ]);
    assert!(seen.ends_with(&warm), "{seen:?}");
    let (code, seen) = run(&["check", "--msrv", "-p", "solo"], &local);
    assert_eq!((code, seen, compilers()), (Some(1), warm, 0));

    // A local toolchain of another release proves no minimum.
    let wrong = format!("toolchains.{release}={}", pinned::sysroot());
    let (code, seen) = run(&["check", "--msrv", "-p", "solo"], &wrong);
    let other = |context: &str| {
        format!(
            "SR2006 the toolchain `{release}` is rustc {newer}, not rustc {release} [only rustc {release} proves that \
             users build with `rust-version` {release}; {}]",
            label(context, release)
        )
    };
    assert_eq!(
        (code, seen),
        (
            Some(1),
            lines(&[
                "context solo none msrv 1.78.0",
                &other("solo: none"),
                "context solo feature:extra msrv 1.78.0",
                &other("solo: feature:extra"),
            ])
        )
    );

    // A path package outside the workspace reaches the member `low`, so the bound solves the requirements of `low` and
    // binds them.
    let members = "[\"app\", \"base\", \"gen\", \"solo\", \"high\", \"edge\", \"low\"]";
    scratch.write(
        "subrosa.toml",
        &format!("[workspace]\nmembers = {members}\n\n[toolchain]\nchannel = \"{pin}\"\n"),
    );
    let vendored = "rust-version = \"1.78\"\n\n[deps]\nvendored = { path = \"../vendor/vendored\" }\n";
    package("edge", vendored, "");
    package("low", "\n[deps]\nalpha = \"1\"\n", "");
    scratch.write(
        "vendor/vendored/Cargo.toml",
        "[package]\nname = \"vendored\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n\
         low = { path = \"../../low\" }\n",
    );
    scratch.write("vendor/vendored/src/lib.rs", "");
    let (code, mut plan) = run(&["check", "--msrv", "--plan", "-p", "edge"], &local);
    plan[1..].sort();
    assert_eq!(
        (code, plan),
        (
            Some(0),
            lines(&[
                "context edge default msrv 1.78.0",
                "unit alpha lib target",
                "unit edge lib target",
                "unit low lib target",
                "unit vendored lib target",
            ])
        )
    );
    let lock = fs::read_to_string(scratch.0.join("subrosa.lock")).unwrap();
    let bindings = "\n[bindings.\"msrv 1.78.0\"]\napp = [\n \"alpha\",\n]\nbase = []\nedge = [\n \"vendored\",\n]\ngen = []\n\
                    high = []\nlow = [\n \"alpha\",\n]\nsolo = []\n";
    assert!(lock.contains(bindings), "{lock}");

    // A promise that does not hold leaves no solution, so each context of its bound fails before compilation.
    package("edge", "rust-version = \"1.78\"\n\n[deps]\nalpha = \"=1.1.0\"\n", "");
    let (code, seen) = run(&["check", "--msrv", "--plan", "-p", "edge"], &local);
    let unsolved = format!(
        "SR6014 `rust-version` 1.78.0 does not hold: `subrosa.lock` holds no `msrv 1.78.0` solution [no versions of the \
         dependencies build with it, as `sr lock` reported; {}]",
        label("edge: default", "1.78.0")
    );
    assert_eq!((code, seen.contains(&unsolved)), (Some(1), true), "{seen:?}");

    // rustc 1.78 reads no edition 2024, so the check fails before each context, as Cargo refuses the manifest at load.
    scratch.write(
        "edge/subrosa.toml",
        "[package]\nname = \"edge\"\nedition = \"2024\"\nrust-version = \"1.78\"\n",
    );
    let (code, seen) = run(&["check", "--msrv", "-p", "edge"], &local);
    let edition = "SR4021 edition `2024` of package `edge` needs rustc 1.85, and its `rust-version` is 1.78 []";
    assert_eq!((code, seen), (Some(1), lines(&[edition])));
}

/// Contract: after `sr import`, `sr test` runs each test that `cargo test --workspace` runs. An example and a bench
/// with `test = true` build with their harness and run. A dev-dependency of a package on itself gives its features to
/// the tests of the package, also to a test crate with `required-features`, and also through a feature that names the
/// package (`own/extra`, as agave `rpc` writes it). The tests link its library by the name of the library. A proc macro
/// that dev-depends on a member with a feature gives that feature to the tests of the member. Catches an import that
/// drops `test = true` of an example, a dependency on itself that the import drops or a feature of it that the load
/// refuses (SR1013), so a test does not compile or does not run, and a feature of a proc macro that reaches only the
/// host build of the member, so its test silently does not run. Oracle:
/// `cargo test --workspace` of these files, run by hand with the pinned toolchain, runs these six tests, and each
/// passes. A locked export must retain the test selection of each example and bench.
/// The example also needs a feature that only a request on a test dependency supplies.
#[test]
fn sr_test_runs_the_test_set_of_cargo_test() {
    let scratch = Scratch::new("test-set");
    let package = |name: &str, more: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n{more}")
    };
    let extra = "#[cfg(feature = \"extra\")]\npub fn extra() -> u8 {\n    1\n}\n";
    let base = format!(
        "{extra}\npub const CHECKED: bool = cfg!(feature = \"checked\");\n\n#[cfg(test)]\nmod tests {{\n    #[cfg(feature = \"extra\")]\n    #[test]\n    fn extra_runs() {{\n        \
         assert_eq!(super::extra(), 1);\n    }}\n\n    #[test]\n    fn always_runs() {{}}\n}}\n"
    );
    let files = [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"show\", \"own\", \"base\", \"mac\"]\nresolver = \"2\"\n".to_owned(),
        ),
        (
            "rust-toolchain.toml",
            format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel()),
        ),
        (
            "show/Cargo.toml",
            package(
                "show",
                "\n[features]\ndefault = [\"base/checked\"]\n\n[target.'cfg(not(miri))'.dev-dependencies]\nbase.path = \"../base\"\n\n\
                 [[example]]\nname = \"ex\"\ntest = true\n\n[[bench]]\nname = \"speed\"\ntest = true\n",
            ),
        ),
        ("show/src/lib.rs", "pub fn e() {}\n".to_owned()),
        (
            "show/examples/ex.rs",
            "fn main() {}\n\n#[test]\nfn example_test_runs() { assert!(base::CHECKED); }\n".to_owned(),
        ),
        ("show/examples/plain.rs", "fn main() {}\n".to_owned()),
        ("show/benches/speed.rs", "#[test]\nfn bench_test_runs() {}\n".to_owned()),
        (
            "own/Cargo.toml",
            package(
                "own",
                "\n[lib]\nname = \"other\"\n\n[features]\nextra = []\ntesting = [\"own/extra\"]\n\n[dev-dependencies]\n\
                 own = { path = \".\", features = [\"testing\"] }\n\n\
                 [[test]]\nname = \"gated\"\nrequired-features = [\"extra\"]\n",
            ),
        ),
        ("own/src/lib.rs", extra.to_owned()),
        (
            "own/tests/main.rs",
            "#[test]\nfn extra_is_on() {\n    assert_eq!(other::extra(), 1);\n}\n".to_owned(),
        ),
        ("own/tests/gated.rs", "#[test]\nfn gated_runs() {}\n".to_owned()),
        (
            "base/Cargo.toml",
            package("base", "\n[features]\nextra = []\nchecked = []\n"),
        ),
        ("base/src/lib.rs", base),
        (
            "mac/Cargo.toml",
            package(
                "mac",
                "\n[lib]\nproc-macro = true\n\n[dev-dependencies]\nbase = { path = \"../base\", features = [\"extra\"] }\n",
            ),
        ),
        (
            "mac/src/lib.rs",
            "#[proc_macro]\npub fn m(input: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    input\n}\n"
                .to_owned(),
        ),
    ];
    for (path, text) in &files {
        scratch.write(&format!("ws/{path}"), text);
    }
    let ws = |args: &[&str]| {
        let mut command = scratch.command(args);
        command.current_dir(scratch.0.join("ws")).output().unwrap()
    };
    let imported = ws(&["import"]);
    let stderr = String::from_utf8_lossy(&imported.stderr);
    assert_eq!(imported.status.code(), Some(0), "{stderr}");
    let exported = ws(&["export", "--locked"]);
    assert_eq!(exported.status.code(), Some(0), "{exported:?}");
    let metadata = cargo::consumer(&scratch.0.join("ws"), &scratch.0.join("cargo-home"))
        .args(["metadata", "--format-version", "1", "--offline", "--locked"])
        .output()
        .unwrap();
    assert_eq!(metadata.status.code(), Some(0), "{metadata:?}");
    let data = Json::parse(std::str::from_utf8(&metadata.stdout).unwrap());
    let show = data
        .get("packages")
        .items()
        .iter()
        .find(|p| p.get("name").text() == "show")
        .unwrap();
    let mut tested = show
        .get("targets")
        .items()
        .iter()
        .filter(|target| target.get("test") == &Json::Bool(true))
        .map(|target| target.get("name").text())
        .collect::<Vec<_>>();
    tested.sort_unstable();
    assert_eq!(tested, ["ex", "show", "speed"]);
    assert_eq!(show.get("features").get("default").texts(), ["base/checked"]);
    assert_eq!(
        show.get("dependencies").items()[0].get("target").text(),
        "cfg(not(miri))"
    );
    let tested = ws(&["--format", "json", "test"]);
    let stdout = String::from_utf8(tested.stdout).unwrap();
    let cases = super::case_fields(&stdout, ["package", "crate", "kind", "name", "outcome"]);
    assert_eq!(
        (tested.status.code(), cases),
        (
            Some(0),
            [
                "base base lib tests::always_runs passed",
                "base base lib tests::extra_runs passed",
                "own gated test gated_runs passed",
                "own main test extra_is_on passed",
                "show ex example example_test_runs passed",
                "show speed bench bench_test_runs passed",
            ]
            .map(str::to_owned)
            .to_vec()
        ),
        "{stdout}"
    );
}

/// Cargo publishes the declared Rust dynamic library and the procedural macro under their crate names.
/// Cargo prefers dynamic standard-library linkage when the Rust library builds as a dependency.
/// Catches an import that replaces the dynamic library with an archive. A consumer must link and load both products.
/// A doctest must also load a library from its test dependencies.
/// Rustdoc must load a procedural macro that uses the library.
#[test]
fn an_import_keeps_the_public_rust_dynamic_libraries() {
    let scratch = Scratch::new("rust-dylib");
    let package =
        |name: &str, tables: &str| format!("[package]\nname = '{name}'\nversion = '1.0.0'\nedition = '2021'\n{tables}");
    let sr = imported(
        &scratch,
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = ['dynamic', 'macros', 'reader']\nresolver = '2'\n",
            ),
            (
                "dynamic/Cargo.toml",
                &package("dynamic", "[lib]\nname = 'answer'\ncrate-type = ['dylib']\n"),
            ),
            ("dynamic/src/lib.rs", "pub fn answer() -> u8 { 40 }"),
            (
                "macros/Cargo.toml",
                &package(
                    "macros",
                    "[lib]\nproc-macro = true\n[dev-dependencies]\ndynamic.path = '../dynamic'\n",
                ),
            ),
            (
                "macros/src/lib.rs",
                "//! ```\n//! assert_eq!(answer::answer() + macros::two!(), 42);\n//! ```\n\
                 #[proc_macro] pub fn two(_: proc_macro::TokenStream) -> proc_macro::TokenStream { \"2\".parse().unwrap() }",
            ),
            (
                "reader/Cargo.toml",
                &package(
                    "reader",
                    "[dependencies]\ndynamic.path = '../dynamic'\nmacros.path = '../macros'\n[build-dependencies]\ndynamic.path = '../dynamic'\n",
                ),
            ),
            (
                "reader/build.rs",
                "fn main() { println!(\"cargo:rustc-env=BUILD_ANSWER={}\", answer::answer()); }",
            ),
            (
                "reader/src/main.rs",
                "fn main() { assert_eq!(env!(\"BUILD_ANSWER\"), answer::answer().to_string()); println!(\"{}\", answer::answer() + macros::two!()); }",
            ),
        ],
    );
    let root = scratch.0.join("ws");
    let manifest = fs::read_to_string(root.join("dynamic/Cargo.toml")).unwrap();
    assert!(manifest.contains("crate-type = [\"dylib\"]"), "{manifest}");
    for (package, dynamic_std) in [("dynamic", false), ("reader", true)] {
        let plan = sr(&["build", "--plan", "--explain", "--format", "json", "-p", package]);
        assert_eq!(plan.status.code(), Some(0));
        let stdout = String::from_utf8(plan.stdout).unwrap();
        let action = records(&stdout, "action")
            .into_iter()
            .map(Json::parse)
            .find(|row| row.get("args").texts().starts_with(&["--crate-name", "answer"]))
            .unwrap();
        assert_eq!(
            action
                .get("args")
                .texts()
                .windows(2)
                .any(|pair| pair == ["-C", "prefer-dynamic"]),
            dynamic_std
        );
    }
    let run = sr(&["run", "-p", "reader"]);
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(run.stdout, b"42\n");
    let docs = sr(&["test", "-p", "macros"]);
    assert_eq!(docs.status.code(), Some(0), "{}", String::from_utf8_lossy(&docs.stderr));
    assert!(String::from_utf8_lossy(&docs.stderr).contains("1 test passed"));
    assert_eq!(sr(&["build", "-p", "dynamic", "-p", "macros"]).status.code(), Some(0));
    for name in ["answer", "macros"] {
        let file = format!("{}{name}{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
        assert!(root.join("target/debug").join(&file).is_file(), "{file}");
    }
    fs::write(root.join("dynamic/src/lib.rs"), "pub fn answer() -> u8 { 41 }").unwrap();
    let edited = sr(&["run", "-p", "reader"]);
    assert_eq!(
        edited.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&edited.stderr)
    );
    assert_eq!(edited.stdout, b"43\n");
    let manifest = root.join("macros/subrosa.toml");
    let deps = fs::read_to_string(&manifest).unwrap().replace("[test-deps]", "[deps]");
    fs::write(manifest, deps).unwrap();
    fs::write(
        root.join("macros/src/lib.rs"),
        "#[proc_macro] pub fn two(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n\
         (answer::answer() - 39).to_string().parse().unwrap()\n}",
    )
    .unwrap();
    let docs = sr(&["doc", "-p", "reader", "--no-deps"]);
    assert_eq!(docs.status.code(), Some(0), "{}", String::from_utf8_lossy(&docs.stderr));
    assert!(root.join("target/doc/reader/index.html").is_file());
}

/// An LTO binary takes bitcode alone. A dynamic library that shares its dependency also needs machine code.
/// A decision from one consumer either wastes a compile or breaks the second link.
/// The fixture requires bitcode alone for `tool`, and machine code when `plugin` is selected. The linked tool
/// must print 42.
#[test]
fn lto_keeps_the_inputs_of_each_link() {
    let scratch = Scratch::new("lto-consumers");
    let sr = imported(
        &scratch,
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers=['common','tool','plugin']\nresolver='2'\n[profile.release]\nlto='fat'\n",
            ),
            (
                "common/Cargo.toml",
                "[package]\nname='common'\nversion='0.1.0'\nedition='2021'\n",
            ),
            ("common/src/lib.rs", "#[inline(never)] pub fn answer() -> u8 { 42 }"),
            (
                "tool/Cargo.toml",
                "[package]\nname='tool'\nversion='0.1.0'\nedition='2021'\n[dependencies]\ncommon.path='../common'",
            ),
            ("tool/src/main.rs", "fn main() { println!(\"{}\", common::answer()); }"),
            (
                "plugin/Cargo.toml",
                "[package]\nname='plugin'\nversion='0.1.0'\nedition='2021'\n[lib]\ncrate-type=['dylib']\n[dependencies]\ncommon.path='../common'",
            ),
            ("plugin/src/lib.rs", "pub fn answer() -> u8 { common::answer() }"),
        ],
    );
    for (selection, expected) in [
        (&["-p", "tool"][..], vec!["linker-plugin-lto"]),
        (&["-p", "tool", "-p", "plugin"][..], vec![]),
    ] {
        let planned = sr(&[
            &["build", "--plan", "--format", "json", "--profile", "release"][..],
            selection,
        ]
        .concat());
        assert_eq!(planned.status.code(), Some(0));
        let text = String::from_utf8(planned.stdout).unwrap();
        let actions: Vec<_> = records(&text, "action").into_iter().map(Json::parse).collect();
        let args = actions
            .iter()
            .map(|row| row.get("args").texts())
            .find(|args| args.starts_with(&["--crate-name", "common"]))
            .unwrap();
        let lto: Vec<_> = args
            .windows(2)
            .filter(|pair| pair[0] == "-C")
            .map(|pair| pair[1])
            .filter(|arg| *arg == "linker-plugin-lto" || arg.starts_with("lto=") || arg.starts_with("embed-bitcode="))
            .collect();
        assert_eq!(lto, expected);
        assert_eq!(
            sr(&[&["build", "--profile", "release"][..], selection].concat())
                .status
                .code(),
            Some(0)
        );
    }
    let ran = sr(&["run", "-p", "tool", "--profile", "release"]);
    assert_eq!(
        (ran.status.code(), ran.stdout.as_slice()),
        (Some(0), b"42\n".as_slice())
    );
}

/// Cargo builds one ordinary library once for all requested Rust products, including under thin LTO.
/// A saved compiler warning must still name that library and each output type after a replay.
/// Stock Cargo supplies the target fields and warning message. Reuse must report the same targets and code.
#[test]
fn a_mixed_library_keeps_its_products_and_diagnostics() {
    let scratch = Scratch::new("mixed-library");
    let sr = imported(
        &scratch,
        &[
            (
                "Cargo.toml",
                "[workspace]\n[package]\nname='supplier'\nversion='1.2.3'\nedition='2021'\n\
                 [lib]\nname='answer'\npath='lib/answer.rs'\ncrate-type=['rlib','dylib']\n[profile.dev]\nlto='thin'\n",
            ),
            ("lib/answer.rs", "pub fn answer() -> u8 { (42) }\n"),
        ],
    );
    // subrosa names each path by its real path. Cargo keeps the spelling of its working directory, and a Windows
    // temporary directory can have a short name. So Cargo runs from the real path.
    let root = fs::canonicalize(scratch.0.join("ws")).unwrap();
    // The fixture uses a local Windows drive, whose canonical path has this prefix.
    #[cfg(windows)]
    let root = PathBuf::from(root.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
    let cargo = cargo::consumer(&root, &scratch.0.join("cargo-home"))
        .args(["build", "--offline", "--message-format=json", "--target-dir"])
        .arg(scratch.0.join("cargo-target"))
        .output()
        .unwrap();
    assert_eq!(
        cargo.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&cargo.stderr)
    );
    let oracle: Vec<_> = String::from_utf8(cargo.stdout)
        .unwrap()
        .lines()
        .map(Json::parse)
        .filter(|row| row.get("reason").text() == "compiler-message")
        .collect();
    let [oracle] = oracle.as_slice() else {
        panic!("{oracle:?}")
    };
    let mut fresh: Option<Json> = None;
    for reused in [false, true] {
        let output = sr(&["--format", "json", "build"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{stdout} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let starts = if reused { &[][..] } else { &["answer"][..] };
        assert_eq!(compiled(&stdout), starts);
        let warnings: Vec<_> = records(&stdout, "diagnostic")
            .into_iter()
            .map(Json::parse)
            .filter(|row| row.get("reason").text() == "compiler-message")
            .collect();
        let [warning]: [Json; 1] = warnings.try_into().unwrap();
        assert_eq!(warning.get("reused"), &Json::Bool(reused));
        for field in ["package_id", "manifest_path"] {
            assert_eq!(warning.get(field), oracle.get(field), "{field}");
        }
        let target = warning.get("target");
        for field in ["name", "kind", "crate_types", "src_path", "edition"] {
            assert_eq!(target.get(field), oracle.get("target").get(field), "{field}");
        }
        assert_eq!(target.get("kind").texts(), ["rlib", "dylib"]);
        let message = warning.get("message");
        assert_eq!(message.get("code").get("code").text(), "unused_parens");
        assert_eq!(message.get("level").text(), "warning");
        if let Some(first) = &fresh {
            assert_eq!(message, first.get("message"));
        }
        fresh = Some(warning);
    }
    let debug = scratch.0.join("ws/target/debug");
    let dylib = format!("{}answer{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    for name in ["libanswer.rlib", &dylib] {
        assert!(debug.join(name).is_file(), "{name}");
    }
}

/// The consumer of [`an_imported_consumer_reads_its_artifacts_by_the_names_of_cargo`]: it calls the library, embeds and
/// runs each program, and prints the variable of each one before the output of its program.
const READS_ARTIFACTS: &str = r#"use std::{fs, path::Path, process::Command};

macro_rules! programs {
    ($($name:literal)*) => { [$(($name, env!($name), &include_bytes!(env!($name))[..])),*] };
}

fn main() {
    println!("library {}", pay_load::answer());
    for (name, path, embedded) in programs![
        "CARGO_BIN_FILE_PAY_LOAD"
        "CARGO_BIN_FILE_PAY_LOAD_pay-load"
        "CARGO_BIN_FILE_PAY_LOAD_un-pack"
        "CARGO_BIN_FILE_MY_TOOL_Tool-Main"
        "CARGO_BIN_FILE_MY_TOOL_tool"
    ] {
        assert!(fs::read(path).unwrap() == embedded, "{name}");
        let ran = Command::new(path).output().unwrap();
        print!("{name} {}", String::from_utf8(ran.stdout).unwrap());
    }
    let last = Path::new(env!("CARGO_BIN_FILE_MY_TOOL_tool")).parent().unwrap();
    assert_eq!(Path::new(env!("CARGO_BIN_DIR_MY_TOOL")), last);
    assert_eq!(option_env!("CARGO_BIN_FILE_MY_TOOL_TOOL_MAIN"), None);
    assert!(include_bytes!(env!("CARGO_STATICLIB_FILE_PAY_LOAD_pay_load")).starts_with(b"!<arch>\n"));
}
"#;

/// Contract: an imported consumer reads the artifacts of a dependency by the names of Cargo alone, and `lib = true` also
/// links its library. The variable has the alias in upper case with `_` for `-`. A binary keeps its written name, and a
/// library has its crate name. The directory variable names the directory of the last binary in the order of their
/// bytes. Catches a binary with an upper-case name, which failed the compile of the consumer with SR5003 or can be the
/// name of another program. Catches a variable that names another program, a lost library, and an import that takes
/// both needs out of `Cargo.toml`. Oracle: with `-Z bindeps`, the pinned Cargo prints the same lines. Each program
/// prints its own name, and an archive starts with `!<arch>`.
#[test]
fn an_imported_consumer_reads_its_artifacts_by_the_names_of_cargo() {
    let scratch = Scratch::new("artifact-names");
    let package = |name: &str, rest: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{rest}")
    };
    let app = package(
        "app",
        "[workspace]\n[dependencies]\npay-load = { path = \"kit\", artifact = [\"bin\", \"staticlib\"], lib = true }\n\
         My-Tool = { path = \"tool\", package = \"tool\", artifact = [\"bin:tool\", \"bin:Tool-Main\"] }\n",
    );
    let kit = package("pay-load", "[lib]\ncrate-type = [\"rlib\", \"staticlib\"]\n");
    let prints = |name: &str| format!("fn main() {{ println!(\"{name}\"); }}\n");
    let sr = imported(
        &scratch,
        &[
            ("Cargo.toml", &app),
            ("src/main.rs", READS_ARTIFACTS),
            ("kit/Cargo.toml", &kit),
            ("kit/src/lib.rs", "pub fn answer() -> u8 { 42 }\n"),
            ("kit/src/main.rs", &prints("pay-load")),
            ("kit/src/bin/un-pack.rs", &prints("un-pack")),
            ("tool/Cargo.toml", &package("tool", "")),
            ("tool/src/main.rs", &prints("tool")),
            ("tool/src/bin/Tool-Main.rs", &prints("Tool-Main")),
        ],
    );
    let output = sr(&["run", "-p", "app"]);
    let expected = "library 42\n\
                    CARGO_BIN_FILE_PAY_LOAD pay-load\n\
                    CARGO_BIN_FILE_PAY_LOAD_pay-load pay-load\n\
                    CARGO_BIN_FILE_PAY_LOAD_un-pack un-pack\n\
                    CARGO_BIN_FILE_MY_TOOL_Tool-Main Tool-Main\n\
                    CARGO_BIN_FILE_MY_TOOL_tool tool\n";
    assert_eq!(
        (output.status.code(), String::from_utf8(output.stdout).unwrap()),
        (Some(0), expected.to_owned())
    );
    // The import replaces `Cargo.toml` with its export, so a Cargo consumer reads both needs from there.
    let exported = fs::read_to_string(scratch.0.join("ws/Cargo.toml")).unwrap();
    let needs = "\n[dependencies]\n\
                 My-Tool = { path = \"tool\", package = \"tool\", artifact = [\"bin:tool\", \"bin:Tool-Main\"] }\n\
                 pay-load = { path = \"kit\", artifact = [\"bin\", \"staticlib\"], lib = true }\n";
    assert!(exported.contains(needs), "{exported}");
}

/// Cargo compiles a library example without a main function. Catches an import that loses its crate type.
/// The build must write each requested library. Export must keep those types on the example target.
/// An editor must see the same output types in a new warning and its saved copy.
#[test]
fn a_library_example_keeps_its_output_types() {
    let scratch = Scratch::new("library-example");
    let run = imported(
        &scratch,
        &[
            (
                "Cargo.toml",
                "[workspace]\n[package]\nname = 'project'\nversion = '1.0.0'\nedition = '2021'\n[[example]]\nname = 'wheel'\ncrate-type = ['rlib', 'staticlib']\n[[example]]\nname = 'widgets'\ncrate-type = ['lib']\n",
            ),
            ("src/lib.rs", "pub fn radius() -> u8 { 4 }\n"),
            ("examples/widgets.rs", "pub fn widgets() {}\n"),
            (
                "examples/wheel.rs",
                "pub fn diameter() -> u8 { (project::radius() * 2) }\n",
            ),
        ],
    );
    for reused in [false, true] {
        let output = run(&["--format", "json", "build", "--kind", "example"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let warnings: Vec<_> = records(&stdout, "diagnostic")
            .into_iter()
            .map(Json::parse)
            .filter(|row| row.get("reason").text() == "compiler-message")
            .collect();
        let [warning] = warnings.as_slice() else {
            panic!("{stdout}")
        };
        let target = warning.get("target");
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        assert_eq!(target.get("name").text(), "wheel");
        assert_eq!(target.get("kind").texts(), ["example"]);
        assert_eq!(target.get("crate_types").texts(), ["rlib", "staticlib"]);
        assert_eq!(warning.get("reused"), &Json::Bool(reused));
    }
    assert_eq!(run(&["test", "--no-run"]).status.code(), Some(0));
    let dir = scratch.0.join("ws/target/debug/examples");
    let native = if cfg!(target_env = "msvc") {
        "wheel.lib"
    } else {
        "libwheel.a"
    };
    for file in ["libwheel.rlib", native, "libwidgets.rlib"] {
        assert!(dir.join(file).is_file(), "{file}");
    }
    assert_eq!(run(&["export"]).status.code(), Some(0));
    let manifest = fs::read_to_string(scratch.0.join("ws/Cargo.toml")).unwrap();
    for (name, types) in [("wheel", "[\"rlib\", \"staticlib\"]"), ("widgets", "[\"lib\"]")] {
        let target = format!("[[example]]\nname = \"{name}\"\npath = \"examples/{name}.rs\"\ncrate-type = {types}\n");
        assert!(manifest.contains(&target), "{manifest}");
    }
    let denied = run(&["--format", "json", "run", "--example", "widgets"]);
    assert_eq!(denied.status.code(), Some(1));
    assert_eq!(
        coded(&denied.stdout),
        ["SR4006 example `widgets` builds lib and has no executable"]
    );
}

/// Cargo applies the test dependencies of a selected member in each build that reaches its library.
/// Zed lost a feature in a procedural macro doctest. Cargo passes that doctest only when it selects the member.
/// The fixture's doctest checks its helper feature. Omitting the selected member's test features fails that
/// assertion.
#[test]
fn a_selected_members_test_features_reach_the_host_library() {
    let scratch = Scratch::new("host-dev-features");
    let manifest = |name: &str, tables: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"1.0.0\"\nedition = \"2021\"\n{tables}")
    };
    let proc_macro = "[lib]\nproc-macro = true\ntest = false\n";
    let attr = manifest(
        "attr",
        &format!("{proc_macro}[dev-dependencies]\nhelper.path = '../helper'\n"),
    );
    let helper = manifest("helper", "[features]\nsupport = []\n");
    let ui = manifest(
        "ui",
        "[lib]\ntest = false\ndoctest = false\n[dev-dependencies]\nhelper = { path = '../helper', features = ['support'] }\n",
    );
    let ui_macro = manifest(
        "ui_macro",
        &format!("{proc_macro}[dev-dependencies]\nui.path = '../ui'\n"),
    );
    let ws = imported(
        &scratch,
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = ['attr', 'helper', 'ui', 'ui_macro']\nresolver = '2'\n",
            ),
            ("attr/Cargo.toml", &attr),
            ("helper/Cargo.toml", &helper),
            ("ui/Cargo.toml", &ui),
            ("ui_macro/Cargo.toml", &ui_macro),
            (
                "attr/src/lib.rs",
                "/// ```\n/// assert!(helper::enabled());\n/// ```\n#[proc_macro]\npub fn demo(input: proc_macro::TokenStream) -> proc_macro::TokenStream { input }\n",
            ),
            (
                "helper/src/lib.rs",
                "pub fn enabled() -> bool { cfg!(feature = \"support\") }\n",
            ),
            ("ui/src/lib.rs", ""),
            ("ui_macro/src/lib.rs", ""),
        ],
    );
    for (selection, status, expected) in [
        (&["-p", "attr", "-p", "ui_macro"][..], 1, "failed"),
        (&[][..], 0, "passed"),
    ] {
        let output = ws(&[&["--format", "json", "test"][..], selection].concat());
        let stdout = String::from_utf8(output.stdout).unwrap();
        let outcomes: Vec<String> = (records(&stdout, "case").into_iter().map(Json::parse))
            .map(|case| case.get("outcome").text().to_owned())
            .collect();
        assert_eq!(
            (output.status.code(), outcomes),
            (Some(status), vec![expected.to_owned()]),
            "{stdout}"
        );
    }
}
