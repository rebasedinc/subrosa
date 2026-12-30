//! The final files of a build in `target/`, and the crates that one compile gives several roots.

use super::Scratch;
use super::age;
use super::clones;
use super::compiled;
use super::file_identity;
use super::json::Json;
use super::pinned;
use super::reaped;
use super::records;
use super::summary;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;
use std::time::UNIX_EPOCH;

/// A private library keeps its full metadata once. A binary and a doctest must still link it.
/// A public archive must supply that metadata to rustc by itself. The constants add metadata without adding object code.
#[test]
fn private_library_metadata_has_one_copy_and_public_archives_link_alone() {
    use std::fmt::Write as _;

    let scratch = Scratch::new("library-metadata");
    let mut source = String::from("pub fn greet() -> &'static str { \"hi\" }\n");
    for index in 0..512 {
        writeln!(source, "pub const VALUE_{index}: u32 = {index};").unwrap();
    }
    scratch.write("util/src/lib.rs", &source);
    scratch.write(
        "app/src/lib.rs",
        "/// ```\n/// assert_eq!(util::VALUE_511, 511);\n/// ```\npub fn example() {}\n",
    );
    let ran = scratch.sr(&["run", "-p", "app"]);
    assert_eq!((ran.status.code(), ran.stdout.as_slice()), (Some(0), &b"hi\n"[..]));
    let archive = scratch
        .outputs()
        .into_iter()
        .flat_map(|dir| fs::read_dir(dir).unwrap())
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name().unwrap().to_string_lossy().starts_with("libutil-")
                && path.extension().is_some_and(|ext| ext == "rlib")
        })
        .unwrap();
    let private = fs::metadata(&archive).unwrap().len();
    let metadata = fs::metadata(archive.with_extension("rmeta")).unwrap().len();
    assert!(
        private < metadata,
        "private archive {private} bytes, separate metadata {metadata} bytes"
    );

    let tested = scratch.sr(&["--format", "json", "test", "-p", "app"]);
    let stdout = String::from_utf8(tested.stdout).unwrap();
    let cases: Vec<_> = records(&stdout, "case").into_iter().map(Json::parse).collect();
    assert_eq!(tested.status.code(), Some(0));
    assert!(
        cases
            .iter()
            .any(|case| case.get("name").text().contains("example (line 1)") && case.get("outcome").text() == "passed"),
        "{stdout}"
    );

    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n[crates.util]\nkind = \"lib\"\ncrate-type = [\"rlib\"]\n",
    );
    assert_eq!(scratch.sr(&["build", "-p", "util"]).status.code(), Some(0));
    let public = scratch.0.join("target/debug/libutil.rlib");
    let bytes = fs::metadata(&public).unwrap().len();
    assert!(
        bytes > private,
        "public archive {bytes} bytes, private archive {private} bytes"
    );
    let exe = scratch.0.join(format!("consumer{}", std::env::consts::EXE_SUFFIX));
    let built = Command::new(Path::new(pinned::sysroot()).join(format!("bin/rustc{}", std::env::consts::EXE_SUFFIX)))
        .current_dir(&*scratch.0)
        .args([
            "--edition=2024",
            "app/src/main.rs",
            "--extern",
            "util=target/debug/libutil.rlib",
            "-o",
        ])
        .arg(&exe)
        .output()
        .unwrap();
    assert_eq!(
        built.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    assert_eq!(Command::new(exe).output().unwrap().stdout, b"hi\n");
}

/// A Mac project can select the Mach-O LLD interface and let rustc find the linker.
/// Forcing Clang sends the direct linker's arguments to the C driver and stops the program from building.
/// The fixture selects the direct linker. The linked program must print `hi`.
#[cfg(target_os = "macos")]
#[test]
fn a_mac_project_can_select_its_linker_by_flavor() {
    let scratch = Scratch::new("linker-flavor");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write(
        "subrosa.toml",
        &format!("{root}\n[profile.dev]\nrustflags = [\"-Clinker-flavor=ld64.lld\"]\n"),
    );
    let run = scratch.sr(&["run", "-p", "app"]);
    assert_eq!(
        (run.status.code(), run.stdout.as_slice()),
        (Some(0), b"hi\n".as_slice()),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

/// Contract: as with Cargo, `warnings = "deny"` leaves a message of the linker a warning. The level of its own lint can
/// deny it. Catches a build that fails with subrosa alone, such as for the warning of the Mac linker about a large
/// unwind table. Oracle: the pinned rustc with `-D warnings` and with `-D linker-messages`.
#[cfg(target_os = "macos")]
#[test]
fn a_message_of_the_linker_ignores_denied_warnings() {
    let scratch = Scratch::new("linker-message");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    for (lint, code, level) in [("warnings", 0, "warning"), ("linker_messages", 1, "error")] {
        let flags = "rustflags = [\"-Clink-arg=-Wl,-multiply_defined,suppress\"]";
        scratch.write(
            "subrosa.toml",
            &format!("{root}\n[profile.dev]\n{flags}\n\n[lints]\n{lint} = \"deny\"\n"),
        );
        let built = scratch.sr(&["build", "--color", "never"]);
        let stderr = String::from_utf8(built.stderr).unwrap();
        let message = format!("{level}: linker stderr: ld: -multiply_defined is obsolete");
        assert!(stderr.lines().any(|line| line == message), "{lint}: {stderr}");
        assert_eq!(built.status.code(), Some(code), "{lint}: {stderr}");
    }
}

/// A packed Apple build places its complete debug bundle beside the declared binary.
/// The identifier uses the executable name even inside another bundle. A missing DWARF file must return on the next build.
/// The stored debug bundle supplies the expected members. Publishing only its top directory would lose the
/// nested symbols.
#[cfg(target_os = "macos")]
#[test]
fn packed_debug_symbols_follow_the_binary() {
    let scratch = Scratch::new("packed-symbols");
    scratch.write(
        "Info.plist",
        r#"<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>unrelated.ancestor</string></dict></plist>"#,
    );
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write(
        "subrosa.toml",
        &format!("{root}\n[profile.dev]\nrustflags = [\"-Csplit-debuginfo=packed\"]\n"),
    );
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"packed-app\"\n[deps]\nutil = true\n",
    );
    let binary = scratch.0.canonicalize().unwrap().join("target/debug/packed-app");
    let bundle = binary.with_added_extension("dSYM");
    let dwarf = bundle.join("Contents/Resources/DWARF/packed_app");
    let build = || {
        let built = scratch.sr(&["build", "--format", "json"]);
        assert_eq!(built.status.code(), Some(0));
        let stdout = String::from_utf8(built.stdout).unwrap();
        assert!(
            records(&stdout, "artifact")
                .iter()
                .any(|row| Path::new(Json::parse(row).get("path").text()) == bundle),
            "{stdout}"
        );
        // Select the compiler output by the actual executable bytes. Its bundle supplies the expected files.
        let executable = fs::read(&binary).unwrap();
        let stored = fs::read_dir(scratch.0.join("store/out"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|dir| fs::read(dir.join("packed_app")).is_ok_and(|bytes| bytes == executable))
            .expect("the store holds the executable")
            .join("packed_app.dSYM");
        for member in ["Contents/Info.plist", "Contents/Resources/DWARF/packed_app"] {
            assert!(
                fs::read(bundle.join(member)).unwrap() == fs::read(stored.join(member)).unwrap(),
                "{member}"
            );
        }
    };
    build();
    let plist = fs::read_to_string(bundle.join("Contents/Info.plist")).unwrap();
    assert!(
        plist.contains("<string>com.apple.xcode.dsym.packed_app</string>"),
        "{plist}"
    );
    fs::remove_file(&dwarf).unwrap();
    build();
}

const MAIN: &str = "fn main() {\n    std::io::stdin().read_line(&mut String::new()).unwrap();\n    println!(\"{}\", util::greet());\n}\n";

fn final_fixture() -> Scratch {
    let scratch = Scratch::new("final");
    scratch.write("app/src/main.rs", MAIN);
    scratch.write("app/src/bin/my-tool.rs", "fn main() {\n    println!(\"tool\");\n}\n");
    let paths =
        "fn main() {\n    println!(\"{}\\n{}\", env!(\"CARGO_BIN_EXE_app\"), env!(\"CARGO_BIN_EXE_my-tool\"));\n}\n";
    scratch.write("app/tests/it.rs", paths);
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nutil = true\n\n[crates.it]\nkind = \"test\"\npath = \"tests/it.rs\"\nharness = false\n",
    );
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.my-plugin]\nkind = \"cdylib\"\npath = \"src/plugin.rs\"\n",
    );
    scratch.write(
        "util/src/plugin.rs",
        "#[unsafe(no_mangle)]\npub extern \"C\" fn plugin() -> u32 {\n    7\n}\n",
    );
    scratch
}

fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

fn listing(debug: &Path) -> Vec<String> {
    let mut names: Vec<String> = (fs::read_dir(debug).unwrap())
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn binary_names() -> Vec<String> {
    let mut finals = vec![exe("app"), exe("my-tool")];
    if cfg!(target_env = "msvc") {
        finals.extend(["app.pdb".to_owned(), "my_tool.pdb".to_owned()]);
        finals.sort();
    }
    finals
}

fn files(debug: &Path) -> Vec<(String, u64, std::time::SystemTime)> {
    (listing(debug).into_iter())
        .map(|name| {
            let metadata = fs::metadata(debug.join(&name)).unwrap();
            let identity = file_identity(&metadata);
            (name, identity, metadata.modified().unwrap())
        })
        .collect::<Vec<_>>()
}

fn run(path: &Path) -> Vec<u8> {
    Command::new(path).output().unwrap().stdout
}

/// Final binaries run from target. Warm and cold builds preserve valid files and repair changed files or damaged copy records.
/// The fixture programs supply the expected output. File identity distinguishes a retained copy from an
/// unnecessary replacement.
#[test]
fn a_build_restores_final_files_and_reuses_intact_copies() {
    let scratch = final_fixture();
    let debug = scratch.0.join("target/debug");
    let (app, tool) = (debug.join(exe("app")), debug.join(exe("my-tool")));
    let built = scratch.sr(&["build"]);
    assert_eq!(built.status.code(), Some(0));
    assert_eq!(listing(&debug), binary_names());
    // Backup tools skip the store and `target/`.
    for dir in ["store", "target"] {
        let tag = fs::read_to_string(scratch.0.join(dir).join("CACHEDIR.TAG")).unwrap();
        assert!(
            tag.starts_with("Signature: 8a477f597d28d172789f06886806bc55\n"),
            "{dir}: {tag}"
        );
    }
    assert_eq!((run(&app), run(&tool)), (b"hi\n".to_vec(), b"tool\n".to_vec()));

    let bytes = fs::read(&app).unwrap();
    let stored = || -> Vec<Vec<u8>> {
        (scratch.outputs().iter())
            .map(|dir| dir.join(exe("app")))
            .filter(|path| path.exists())
            .map(|path| fs::read(path).unwrap())
            .collect()
    };
    assert_eq!(stored(), std::slice::from_ref(&bytes));
    fs::write(&app, b"changed").unwrap();
    fs::remove_file(&tool).unwrap();
    // A hard link shares the file of the store, so the write reached it. A clone is a file of its own.
    let linked = !clones(&scratch.0);
    let written = if linked { b"changed".to_vec() } else { bytes.clone() };
    assert_eq!(stored(), [written]);
    scratch.sr(&["build"]);
    // The build linked again the binary that changed through its link, and the store holds one file of it.
    assert_eq!((run(&app), run(&tool)), (b"hi\n".to_vec(), b"tool\n".to_vec()));
    assert_eq!(stored(), [fs::read(&app).unwrap()]);
    if !linked {
        assert_eq!(fs::read(&app).unwrap(), bytes);
    }
    // The build that wrote a file again keeps the stat of the new file, so a second removal is a change too.
    fs::remove_file(&tool).unwrap();
    scratch.sr(&["build"]);
    assert!(tool.exists(), "a final file that a build wrote again did not come back");

    let before = files(&debug);
    scratch.sr(&["build"]);
    assert_eq!(files(&debug), before, "a warm no-op wrote `target/`");

    let state = scratch.0.join("store/state");
    fs::remove_dir_all(&state).unwrap();
    let cold = scratch.sr(&["build"]);
    assert_eq!(cold.status.code(), Some(0));
    assert_eq!(files(&debug), before, "a cold engine repeated an equal final copy");
    let canonical = fs::canonicalize(&app).unwrap();
    // The native root omits the verbatim prefix of a canonical Windows drive path.
    #[cfg(windows)]
    let canonical = PathBuf::from(canonical.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
    let note = subrosa::digest::B3::of(canonical.as_os_str().as_encoded_bytes());
    fs::write(
        scratch.0.join("store/materialized-v1").join(note.hex().digits(32)),
        b"broken",
    )
    .unwrap();
    fs::remove_dir_all(&state).unwrap();
    let repaired = scratch.sr(&["build"]);
    assert_eq!(repaired.status.code(), Some(0));
    assert_eq!(stored(), [fs::read(&app).unwrap()]);
    for (old, new) in before.iter().zip(files(&debug)) {
        assert_eq!(old.0, new.0);
        // A link is in place by its identity, so it needs no note.
        if old.0 == exe("app") && !linked {
            assert_ne!(*old, new, "a damaged note prevented the required copy");
        } else {
            assert_eq!(*old, new, "an intact note or a link repeated a final copy");
        }
    }
}

/// A successful build replaces a running binary. A failed build leaves every final file intact.
/// The fixture supplies each program version and one compiler failure. The running process still prints the
/// first version.
#[test]
fn a_build_replaces_running_programs_after_success() {
    let scratch = final_fixture();
    let debug = scratch.0.join("target/debug");
    let app = debug.join(exe("app"));
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let before = files(&debug);
    let mut old = reaped::Reaped(Some(
        Command::new(&app)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    scratch.write("app/src/main.rs", &MAIN.replace("\"{}\"", "\"hello {}\""));
    let edited = scratch.sr(&["build"]);
    assert_eq!(edited.status.code(), Some(0));
    assert_eq!(run(&app), b"hello hi\n");
    let tool_files = |files: Vec<(String, u64, std::time::SystemTime)>| {
        (files.into_iter())
            .filter(|(name, ..)| name.starts_with("my"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        tool_files(files(&debug)),
        tool_files(before),
        "an edit of `app` wrote `my-tool`"
    );
    let ran = old.0.take().unwrap().wait_with_output().unwrap();
    assert_eq!(ran.stdout, b"hi\n");
    // On Windows the running binary went aside. The next write of the file removes what no program runs.
    scratch.write("app/src/main.rs", &MAIN.replace("\"{}\"", "\"hey {}\""));
    scratch.sr(&["build"]);
    assert_eq!((listing(&debug), run(&app)), (binary_names(), b"hey hi\n".to_vec()));

    // A denied warning fails the build, which keeps the outcome of each action.
    let before = files(&debug);
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &format!("{root}\n[lints]\nwarnings = \"deny\"\n"));
    scratch.write(
        "util/src/lib.rs",
        "pub fn greet() -> &'static str {\n    let unused = 0;\n    \"hey\"\n}\n",
    );
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(1));
    assert_eq!(files(&debug), before, "a failed build wrote `target/`");
}

/// Artifact records name every final file. Target selection places binaries and libraries in the requested directory.
/// The fixture names its products and target directory. An artifact with a wrong path changes the exact record
/// list.
#[test]
fn a_build_places_the_requested_artifacts_in_target() {
    let scratch = final_fixture();
    let debug = scratch.0.join("target/debug");
    let (app, tool) = (debug.join(exe("app")), debug.join(exe("my-tool")));
    let stdout = String::from_utf8(scratch.sr(&["build", "--format", "json"]).stdout).unwrap();
    let toolchain = String::from_utf8(scratch.sr(&["query", "toolchain", "--format", "json"]).stdout).unwrap();
    let (_, host) = toolchain.split_once(r#""host":""#).unwrap();
    let host = host.split('"').next().unwrap();
    let records: Vec<(PathBuf, &str)> = (stdout.lines())
        .filter_map(|line| line.strip_prefix(r#"{"type":"artifact","path":""#))
        .map(|line| {
            let (path, rest) = line.split_once(r#"","crate""#).unwrap();
            (fs::canonicalize(path.replace(r"\\", r"\")).unwrap(), rest)
        })
        .collect();
    let record = |name: &str| format!(r#":"{name}","kind":"bin","target":"{host}","profile":"dev"}}"#);
    let (app_record, tool_record) = (record("app"), record("my-tool"));
    // Each final file of a crate has its record: on MSVC its PDB too.
    let canonical = |path: &PathBuf| fs::canonicalize(path).unwrap();
    let mut expected = Vec::new();
    for (main, pdb, record) in [(&app, "app.pdb", &app_record), (&tool, "my_tool.pdb", &tool_record)] {
        expected.push((canonical(main), record.as_str()));
        if cfg!(target_env = "msvc") {
            expected.push((canonical(&debug.join(pdb)), record.as_str()));
        }
    }
    assert_eq!(records, expected);

    // With `--target`, each final file of the target role goes into the directory of its triple.
    assert_eq!(scratch.sr(&["build", "--target", host]).status.code(), Some(0));
    assert!(
        scratch
            .0
            .join("target")
            .join(host)
            .join("debug")
            .join(exe("app"))
            .exists()
    );

    // A stat of a final file that fails for another reason than its absence fails the build.
    #[cfg(unix)]
    {
        fs::remove_dir_all(&debug).unwrap();
        std::os::unix::fs::symlink("debug", &debug).unwrap();
        let looped = String::from_utf8(scratch.sr(&["build"]).stderr).unwrap();
        assert!(looped.contains("error[SR0012]"), "{looped}");
    }

    // A test names each binary of its package, which is in its place. A test harness stays in the store, by the name of
    // its crate and the hex of its unit.
    fs::remove_dir_all(scratch.0.join("target")).unwrap();
    assert_eq!(scratch.sr(&["build", "--kind", "test"]).status.code(), Some(0));
    let it = (scratch.outputs().iter())
        .flat_map(|dir| fs::read_dir(dir).unwrap().flatten().map(|entry| entry.path()))
        .find(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with("it-") && path.extension().unwrap_or_default() == std::env::consts::EXE_EXTENSION
        })
        .unwrap();
    let named = String::from_utf8(run(&it)).unwrap();
    let named: Vec<PathBuf> = named.lines().map(|path| fs::canonicalize(path).unwrap()).collect();
    assert_eq!(
        (named, listing(&debug)),
        (vec![canonical(&app), canonical(&tool)], binary_names())
    );

    assert_eq!(scratch.sr(&["build", "--kind", "cdylib"]).status.code(), Some(0));
    let plugin = format!(
        "{}my_plugin{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    let mut finals = binary_names();
    finals.push(plugin);
    if cfg!(target_env = "msvc") {
        finals.extend(["my_plugin.dll.lib".to_owned(), "my_plugin.pdb".to_owned()]);
    }
    finals.sort();
    assert_eq!(listing(&debug), finals);
}

/// Contract (owner, 2026-11-11): a request with no `--kind` takes the library of a package as
/// Cargo does, also one that is only a `cdylib`. `sr check` checks the library one time, also one of the kinds `cdylib`
/// and `lib`, also with `--kind lib`. `sr build` builds the library in each of its kinds, also with `--kind lib`, and
/// gives the file of each `cdylib`. `sr test` runs the unit tests of each library one time, and the
/// doctests only of a library of the kind `lib`. `sr doc` documents each library one time. Catches a
/// default request that leaves out a library that is only a `cdylib`, a library of two kinds that checks or tests two
/// times, a build with no file of a `cdylib`, a `--kind lib` build of one kind, a doctest of a library that is no
/// `lib`, and docs that leave out a crate for another of its name (SR4027). Oracle: cargo 0.102.0-nightly of the pin
/// (nightly-2026-10-15) on the two packages as Cargo manifests, `crate-type = ["cdylib"]` and `["cdylib", "rlib"]`:
/// one rustc for each library in `cargo check -v`, each crate type of each library in `cargo build -v` (also with
/// `--lib`) and the file `lib<name>` of each in `target/debug`, one unit test of each and the doctest of `both` alone
/// in `cargo test`, and `target/doc/<name>/` of each after `cargo doc`.
#[test]
fn a_default_request_takes_each_library_as_cargo_does() {
    let scratch = Scratch::new("libraries");
    let root = format!(
        "[workspace]\nmembers = [\"only\", \"both\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    // The manifests that `sr import` writes for a `[lib]` with these crate types.
    scratch.write(
        "only/subrosa.toml",
        "[package]\nname = \"only\"\n\n[crates.only]\nkind = \"cdylib\"\n",
    );
    scratch.write(
        "both/subrosa.toml",
        "[package]\nname = \"both\"\n\n[crates.both]\nkind = [\"cdylib\", \"lib\"]\n",
    );
    let library = "/// Adds one.\n///\n/// ```\n/// assert_eq!(1 + 1, 2);\n/// ```\n#[unsafe(no_mangle)]\n\
                   pub extern \"C\" fn add_one(x: i32) -> i32 {\n    x + 1\n}\n\n\
                   #[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() {\n        \
                   assert_eq!(super::add_one(1), 2);\n    }\n}\n";
    scratch.write("only/src/lib.rs", library);
    scratch.write("both/src/lib.rs", library);

    let roots = |command: &[&str]| {
        let planned = scratch.sr(&[command, &["--plan", "--format", "json"]].concat());
        let stdout = String::from_utf8(planned.stdout).unwrap();
        let mut roots: Vec<String> = (records(&stdout, "unit").into_iter())
            .filter(|line| line.contains(r#""root":true"#))
            .map(|line| {
                let unit = Json::parse(line);
                ["crate", "kind"].map(|key| unit.get(key).text()).join(" ")
            })
            .collect();
        roots.sort();
        roots
    };
    assert_eq!(roots(&["check"]), ["both lib", "only cdylib"]);
    assert_eq!(roots(&["check", "--kind", "lib"]), ["both lib", "only cdylib"]);
    // `sr build --kind lib` builds the library in each of its kinds, as `cargo build --lib` does.
    for build in [&["build"][..], &["build", "--kind", "lib"]] {
        assert_eq!(roots(build), ["both cdylib", "both lib", "only cdylib"]);
    }

    let built = scratch.sr(&["build"]);
    assert_eq!(built.status.code(), Some(0));
    let file = |name: &str| format!("{}{name}{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    let mut finals = vec![file("both"), file("only")];
    if cfg!(target_env = "msvc") {
        finals.extend(["both.dll.lib", "both.pdb", "only.dll.lib", "only.pdb"].map(str::to_owned));
    }
    finals.sort();
    let mut listing: Vec<String> = (fs::read_dir(scratch.0.join("target/debug")).unwrap())
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    listing.sort();
    assert_eq!(listing, finals);

    let tested = scratch.sr(&["--format", "json", "test"]);
    let stdout = String::from_utf8(tested.stdout).unwrap();
    let mut cases: Vec<String> = (records(&stdout, "case").into_iter())
        .map(|line| {
            let case = Json::parse(line);
            ["crate", "kind", "name", "outcome"]
                .map(|key| case.get(key).text())
                .join(" ")
        })
        .collect();
    cases.sort();
    // Cargo names a doctest by the path of its file with the separator of the host.
    let doctest = "both lib both/src/lib.rs - add_one (line 3) passed".replace('/', std::path::MAIN_SEPARATOR_STR);
    assert_eq!(
        (tested.status.code(), cases),
        (
            Some(0),
            vec![
                doctest,
                "both lib tests::adds passed".to_owned(),
                "only cdylib tests::adds passed".to_owned()
            ]
        ),
        "{stdout}"
    );

    let documented = scratch.sr(&["doc"]);
    let stderr = String::from_utf8_lossy(&documented.stderr);
    assert_eq!(documented.status.code(), Some(0), "{stderr}");
    assert!(!stderr.contains("SR4027"), "{stderr}");
    for name in ["both", "only"] {
        assert!(
            scratch.0.join("target/doc").join(name).join("index.html").is_file(),
            "{name}"
        );
    }
}

/// Contract: with no target in the request, or with the triple of the host, a library that a build
/// script and a binary both link has a host unit and a target unit. In a build, the host unit takes the settings and
/// the ID of the target unit when the two differ only in a deferred `debug`, so both have one key and compile once, as
/// Cargo shares one unit. A check checks the target unit and builds the host unit, as Cargo does, and a later build
/// takes that host compile for the target unit. A host table that sets `debug`, other features, or a dependency with
/// other features in each role keep two compiles, as in Cargo. Catches a library that compiles twice where Cargo
/// compiles it once (libc on ripgrep), a check that builds the target unit, and a share that one of the three
/// forbids. Catches a second compile under `--target <host>`, and a build script that does not link the one compile.
/// Oracle: the unit graph of the pinned Cargo (`--unit-graph`) for this fixture as Cargo manifests, by
/// hand: one unit of `shared` in a build, a check unit and a build unit in a check, and two build units with
/// `[profile.dev.build-override] debug = 0`, with the feature `extra` on the build dependency, and
/// with the feature `x` of `leaf` on the normal dependency alone. With `--target <host>`, Cargo keeps two units with
/// equal flags. They have one triple, so subrosa gives both one invocation (owner, 2026-12-08), and the program
/// prints the value of `shared` from its build script and from its own link. The counts are the actions of the
/// fixture, by hand.
#[test]
fn a_library_of_a_build_script_and_a_binary_compiles_once() {
    let scratch = Scratch::new("shared-unit");
    fs::remove_dir_all(scratch.0.join("util")).unwrap();
    let root = |host: &str| {
        format!(
            "[workspace]\nmembers = [\"app\"]\n\n[toolchain]\nchannel = \"{}\"\n\n[profile.dev.deps]\nopt-level = 0\n{host}",
            pinned::channel()
        )
    };
    scratch.write("subrosa.toml", &root(""));
    let shared = |deps: &str| {
        format!(
            "[package]\nname = \"shared\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\nextra = []\n{deps}"
        )
    };
    scratch.write("shared/Cargo.toml", &shared(""));
    scratch.write(
        "shared/src/lib.rs",
        "pub fn value() -> u32 {\n    if cfg!(feature = \"extra\") { 2 } else { 1 }\n}\n",
    );
    let app = |deps: &str, features: &str| {
        format!(
            "[package]\nname = \"app\"\n\n[deps]\nshared = {{ path = \"../shared\" }}\n{deps}\n\
             [build-deps]\nshared = {{ path = \"../shared\"{features} }}\n"
        )
    };
    scratch.write("app/subrosa.toml", &app("", ""));
    scratch.write(
        "app/build.rs",
        "fn main() {\n    println!(\"cargo::rustc-env=SHARED={}\", shared::value());\n}\n",
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{} {}\", env!(\"SHARED\"), shared::value());\n}\n",
    );
    // The distinct `-C metadata` of the compiles of `shared` in the plan of `sr build <args>`: one when they share it.
    let metadata = |args: &[&str]| {
        let output = scratch.sr(&[&["build", "--plan", "--format", "json"][..], args].concat());
        assert_eq!(output.status.code(), Some(0));
        let stdout = String::from_utf8(output.stdout).unwrap();
        let units: Vec<Json> = records(&stdout, "unit").into_iter().map(Json::parse).collect();
        let actions: Vec<Json> = records(&stdout, "action").into_iter().map(Json::parse).collect();
        let shared: Vec<&Json> = (units.iter())
            .filter(|unit| unit.get("package").text() == "shared")
            .map(|unit| unit.get("index"))
            .collect();
        let mut seen: Vec<String> = (actions.iter())
            .filter(|action| action.get("run") == &Json::Bool(false) && shared.contains(&action.get("unit")))
            .flat_map(|action| action.get("args").items())
            .map(|arg| arg.text().to_owned())
            .filter(|arg| arg.starts_with("metadata="))
            .collect();
        seen.sort_unstable();
        seen.dedup();
        seen.len()
    };
    assert_eq!(metadata(&[]), 1);
    assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
    // The compile, the build script, its run, and `app`: `shared` compiles once, and its second action takes the result.
    let built = scratch.sr(&["build"]);
    assert_eq!(summary(&built), "profile=dev · 4 compiled, 1 reused\n");
    let exe = scratch
        .0
        .join("target/debug")
        .join(format!("app{}", std::env::consts::EXE_SUFFIX));
    let ran = Command::new(exe).output().unwrap();
    assert_eq!(String::from_utf8(ran.stdout).unwrap(), "1 1\n");
    // A check of `shared`, a build of `shared`, the build script, its run, and a check of `app`. Then a build takes the
    // build of `shared` and compiles `app` alone.
    for (command, compiled, reused) in [("check", 5, 0), ("build", 1, 4)] {
        let (code, stdout) = scratch.sr_in("checked", &[command, "--format", "json"]);
        assert_eq!(code, Some(0), "{stdout}");
        let build =
            format!(r#"{{"type":"build","profile":"dev","compiled":{compiled},"reused":{reused},"failed":[]}}"#);
        assert_eq!(records(&stdout, "build"), [build], "{command}");
    }
    let host = &*super::support::host();
    assert_eq!(metadata(&["--target", host]), 1);
    assert_eq!(scratch.sr(&["build", "--target", host]).status.code(), Some(0));
    let exe = (scratch.0.join("target").join(host).join("debug")).join(format!("app{}", std::env::consts::EXE_SUFFIX));
    let ran = Command::new(exe).output().unwrap();
    assert_eq!(String::from_utf8(ran.stdout).unwrap(), "1 1\n");
    scratch.write("app/subrosa.toml", &app("", ", features = [\"extra\"]"));
    assert_eq!(metadata(&[]), 2);
    scratch.write("app/subrosa.toml", &app("", ""));
    scratch.write("subrosa.toml", &root("\n[profile.dev.host]\ndebug = \"none\"\n"));
    assert_eq!(metadata(&[]), 2);
    scratch.write("subrosa.toml", &root(""));
    scratch.write(
        "leaf/Cargo.toml",
        "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\nx = []\n",
    );
    scratch.write("leaf/src/lib.rs", "");
    scratch.write(
        "shared/Cargo.toml",
        &shared("\n[dependencies]\nleaf = { path = \"../leaf\" }\n"),
    );
    scratch.write(
        "app/subrosa.toml",
        &app("leaf = { path = \"../leaf\", features = [\"x\"] }\n", ""),
    );
    assert_eq!(metadata(&[]), 2);
}

/// A library edit in another worktree must keep the compiler output path and write to a private slot.
/// Different output names made rustc discard every unchanged object in a verified copy.
#[test]
fn a_library_keeps_its_output_name_across_worktrees() {
    let scratch = Scratch::new("library-worktree");
    let build = |name: &str| {
        let root = scratch.0.parent().unwrap().join(name);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir(root.join("target")).unwrap();
        fs::write(
            root.join("subrosa.toml"),
            format!(
                "[package]\nname = \"example\"\n[toolchain]\nchannel = \"{}\"\n\
                 [crates.example]\nkind = \"lib\"\ncrate-type = [\"rlib\"]\n",
                pinned::channel()
            ),
        )
        .unwrap();
        fs::write(
            root.join("src/lib.rs"),
            format!("pub fn label() -> &'static str {{ \"{name}\" }}\n"),
        )
        .unwrap();
        let built = scratch.command(&["build"]).current_dir(&root).output().unwrap();
        assert_eq!(
            built.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let links = root.join("target/.subrosa/links");
        let [store]: [_; 1] = super::entries(&links).try_into().unwrap();
        let [link]: [_; 1] = super::entries(&store).try_into().unwrap();
        let private = fs::read_link(&link).unwrap();
        let archive = root.join("target/debug/libexample.rlib");
        (link.strip_prefix(&root).unwrap().to_owned(), private, archive)
    };
    let (first, old, original) = build("first");
    let bytes = fs::read(&original).unwrap();
    let (second, new, edited) = build("second");
    assert_eq!(first, second);
    assert_ne!(old, new);
    assert_ne!(fs::read(edited).unwrap(), bytes);
    assert_eq!(fs::read(original).unwrap(), bytes);
}

/// A type error must leave the last verified session available for the repair.
/// Discarding the private directory lost every object of the last successful build.
#[test]
fn a_failed_compile_keeps_the_last_verified_session() {
    let scratch = Scratch::new("repair-session");
    let build = || scratch.sr(&["build", "-p", "util"]);
    assert_eq!(build().status.code(), Some(0));
    let slots = super::entries(&scratch.0.join("store/incr-v1"));
    let slot = super::entries(&slots[0])
        .into_iter()
        .find(|path| path.is_dir() && path.to_string_lossy().ends_with("-build"))
        .unwrap();
    let before = super::basics::tree(&slot);
    let seal = fs::read(slot.with_extension("lock")).unwrap();
    assert!(!seal.is_empty());
    scratch.write("util/src/lib.rs", "pub fn greet() -> &'static str { 17 }\n");
    let failed = build();
    assert_eq!(failed.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&failed.stderr).contains("E0308"));
    assert_eq!(fs::read(slot.with_extension("lock")).unwrap(), seal);
    assert_eq!(super::basics::tree(&slot), before);
    scratch.write("util/src/lib.rs", "pub fn greet() -> &'static str { \"ready\" }\n");
    assert_eq!(scratch.sr(&["run", "-p", "app"]).stdout, b"ready\n");
}

/// Contract: a check compiles each crate that it runs or loads, or whose file it needs, with `rustc`, as a build does,
/// and Clippy reads the source of that crate in one compile of its own. So `sr build` after `sr check` starts no build
/// script, no run of one, no library of the host, and no artifact dependency, until its source changes. A finding shows
/// once, its edit goes in once, and a denied lint of Clippy starts no script again. A setting such as `panic` sets a cfg
/// on one side, and the code of each side has its findings. Catches a script that runs again because two drivers compile
/// it, a script that Clippy does not read, a finding that both compiles give, and host code that no report reads. Oracle:
/// the fixture, by hand.
#[test]
fn a_build_after_a_check_starts_no_unchanged_script() {
    let scratch = Scratch::new("clippy-host");
    let lints = |table: &str| scratch.root(&["util", "app", "tool"], &format!("\n[lints.clippy]\n{table}"));
    lints("");
    let library = "pub fn greet() -> &'static str {\n    return \"hi\";\n}\n";
    scratch.write("util/src/lib.rs", library);
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = 'app'\n[deps]\ntool = { artifact = 'bin' }\n[build-deps]\nutil = true\n",
    );
    scratch.write("tool/subrosa.toml", "[package]\nname = 'tool'\n[deps]\nutil = true\n");
    scratch.write("tool/src/main.rs", "fn main() { println!(\"{}\", util::greet()); }\n");
    scratch.write(
        "app/build.rs",
        "fn main() {\n    let text = (util::greet());\n    println!(\"cargo::rustc-env=MSG={text}\");\n}\n",
    );
    scratch.write("app/src/main.rs", "fn main() { println!(\"{}\", env!(\"MSG\")); }\n");
    // The exit code, the crate of each start, and each finding.
    let run = |command: &str| {
        let output = scratch.sr(&[command, "--format", "json"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let mut found: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .filter(|record| record.get("reason").text() == "compiler-message")
            .map(|record| {
                let message = record.get("message");
                format!(
                    "{} {}",
                    message.get("level").text(),
                    message.get("code").get("code").text()
                )
            })
            .collect();
        found.sort();
        (output.status.code(), compiled(&stdout), found)
    };
    let expected = |code: i32, starts: &[&str], found: &[&str]| {
        let owned = |list: &[&str]| list.iter().map(|&text| text.to_owned()).collect::<Vec<_>>();
        (Some(code), owned(starts), owned(found))
    };
    let script = "build-script-build";
    let (parens, warned) = ("warning unused_parens", "warning clippy::needless_return");
    // rustc and Clippy each read `util`, `tool` and the script, and the script runs once.
    let cold = ["app", script, script, script, "tool", "tool", "util", "util"];
    assert_eq!(run("check"), expected(0, &cold, &[warned, parens]));
    assert_eq!(run("build"), expected(0, &["app"], &[parens]));
    assert_eq!(run("check"), expected(0, &[], &[warned, parens]));
    lints("needless_return = 'deny'\n");
    let checked = ["app", script, "tool", "util"];
    let denied = expected(1, &checked, &["error clippy::needless_return", parens]);
    assert_eq!(run("check"), denied);
    lints("");
    assert_eq!(scratch.sr(&["fix"]).status.code(), Some(0));
    let read = |path: &str| fs::read_to_string(scratch.0.join(path)).unwrap();
    assert_eq!(
        (read("util/src/lib.rs"), read("app/build.rs")),
        (
            "pub fn greet() -> &'static str {\n    \"hi\"\n}\n".to_owned(),
            "fn main() {\n    let text = util::greet();\n    println!(\"cargo::rustc-env=MSG={text}\");\n}\n"
                .to_owned()
        )
    );
    assert_eq!(scratch.sr(&["run", "-p", "app"]).stdout, b"hi\n");
    // The script links the `util` of the host, which unwinds in each profile.
    lints("[profile.dev]\npanic = 'abort'\n");
    let side = |panic: &str| format!("#[cfg(panic = \"{panic}\")]\npub fn greet() -> u8 {{\n    return (1);\n}}\n");
    scratch.write("util/src/lib.rs", &(side("abort") + &side("unwind")));
    let both = [
        "app", script, script, script, "tool", "tool", "util", "util", "util", "util",
    ];
    assert_eq!(run("check"), expected(0, &both, &[warned, warned, parens, parens]));
}

/// Contract: a member library that a build script and a binary both link compiles
/// once in a build, as Cargo compiles one unit of it. Its target compile is incremental, and its host unit takes the
/// result of that compile. An edit of the member compiles it once, and the build script and the binary both read the
/// edit. A check checks the target unit and builds the host unit in the slot of the target build, so a later build
/// takes that compile for the target unit. Catches a member that compiles twice, a host unit that reads a library from
/// before an edit, and a host compile of a check that a later build compiles again. Oracle: the unit graph of the
/// pinned Cargo for this fixture as Cargo manifests (one unit of `util`, incremental), and the actions of the fixture
/// and the output of `app`, by hand.
#[test]
fn a_member_of_a_build_script_and_a_binary_compiles_once() {
    let scratch = Scratch::new("shared-member");
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nutil = true\n\n[build-deps]\nutil = true\n",
    );
    scratch.write(
        "app/build.rs",
        "fn main() {\n    println!(\"cargo::rustc-env=GREETING={}\", util::greet());\n}\n",
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{} {}\", env!(\"GREETING\"), util::greet());\n}\n",
    );
    let exe = scratch
        .0
        .join("target/debug")
        .join(format!("app{}", std::env::consts::EXE_SUFFIX));
    let greet = |greeting: &str| {
        let source = format!("pub fn greet() -> &'static str {{\n    \"{greeting}\"\n}}\n");
        scratch.write("util/src/lib.rs", &source);
    };
    let ran = |greeting: &str| {
        let ran = Command::new(&exe).output().unwrap();
        assert_eq!(
            String::from_utf8(ran.stdout).unwrap(),
            format!("{greeting} {greeting}\n")
        );
    };
    // The compile of `util`, the build script, its run, and `app`. The host action of `util` takes the compile. So
    // does it after an edit of `util`.
    for greeting in ["hi", "hello"] {
        greet(greeting);
        assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 4 compiled, 1 reused\n");
        ran(greeting);
    }
    // A check of `util`, a build of `util`, the build script, its run, and a check of `app`. Then a build takes the
    // build of `util` and compiles `app` alone.
    greet("hey");
    assert_eq!(summary(&scratch.sr(&["check"])), "profile=dev · 5 compiled, 0 reused\n");
    assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 1 compiled, 4 reused\n");
    ran("hey");
}

/// Contract: with no target in the request, a host library with a deferred `debug` takes the `debug` of a target
/// library of its crate whose other settings, features, and cfg are equal, also when their inputs differ, as Cargo
/// resolves a deferred debuginfo. The two keep two compiles with their own IDs, and the build script of their package
/// runs once. Catches a host library with no debug information, whose run of the build script differs in `DEBUG` and
/// runs again. Oracle: the unit graph of the pinned Cargo (`--unit-graph`) for this fixture as Cargo manifests, by
/// hand: two units of the library of `shared`, each with `debuginfo` 2, and one run of its build script.
#[test]
fn a_library_whose_inputs_differ_in_each_role_runs_its_build_script_once() {
    let scratch = Scratch::new("deferred-debug");
    fs::remove_dir_all(scratch.0.join("util")).unwrap();
    scratch.write(
        "subrosa.toml",
        &format!(
            "[workspace]\nmembers = [\"app\"]\n\n[toolchain]\nchannel = \"{}\"\n\n\
             [profile.dev.deps]\nopt-level = 0\ndebug = \"full\"\n",
            pinned::channel()
        ),
    );
    scratch.write(
        "leaf/Cargo.toml",
        "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\nx = []\n",
    );
    scratch.write("leaf/src/lib.rs", "");
    scratch.write(
        "shared/Cargo.toml",
        "[package]\nname = \"shared\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [dependencies]\nleaf = { path = \"../leaf\" }\n",
    );
    scratch.write("shared/build.rs", "fn main() {}\n");
    scratch.write("shared/src/lib.rs", "");
    // `leaf` takes the feature `x` on the normal side alone, so the two libraries of `shared` differ in one input.
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nshared = { path = \"../shared\" }\n\
         leaf = { path = \"../leaf\", features = [\"x\"] }\n\n[build-deps]\nshared = { path = \"../shared\" }\n",
    );
    scratch.write("app/build.rs", "fn main() {}\n");
    scratch.write("app/src/main.rs", "fn main() {}\n");
    let output = scratch.sr(&["build", "--plan", "--format", "json"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let units: Vec<Json> = records(&stdout, "unit").into_iter().map(Json::parse).collect();
    let actions: Vec<Json> = records(&stdout, "action").into_iter().map(Json::parse).collect();
    let crate_of = |action: &Json| {
        let unit = units
            .iter()
            .find(|unit| unit.get("index") == action.get("unit"))
            .unwrap();
        (unit.get("package").text(), unit.get("kind").text())
    };
    // The `-C metadata` and the `-C debuginfo` of each compile of the library of `shared`, and the runs of its script.
    let mut compiles: Vec<(&str, &str)> = (actions.iter())
        .filter(|action| action.get("run") == &Json::Bool(false) && crate_of(action) == ("shared", "lib"))
        .map(|action| {
            let args = action.get("args").items();
            let value = |prefix: &str| (args.iter()).find_map(|arg| arg.text().strip_prefix(prefix)).unwrap();
            (value("metadata="), value("debuginfo="))
        })
        .collect();
    compiles.sort_unstable();
    compiles.dedup();
    let debug: Vec<&str> = compiles.iter().map(|&(_, debug)| debug).collect();
    let runs = (actions.iter())
        .filter(|action| action.get("run") == &Json::Bool(true) && crate_of(action).0 == "shared")
        .count();
    assert_eq!((debug, runs), (vec!["2", "2"], 1));
}

/// Contract: Cargo resolves a proc macro of the request once more for the target, with the features of the request
/// alone. So the target build of a member that the proc macro depends on takes what those features ask, and a feature
/// that an edge of another member enables on the proc macro reaches only the host build. Catches a target build that
/// takes each feature of the host build of the proc macro (the plan-only oracle, wasmtime
/// `wasmtime-internal-wit-bindgen`). Oracle: the unit graph of the pinned Cargo (`--unit-graph --workspace`) for this
/// fixture as Cargo manifests, by hand: `gen` on the host with `extra`, and on the target with no feature.
#[test]
fn a_feature_that_another_member_gives_a_proc_macro_stays_on_the_host() {
    let scratch = Scratch::new("macro-request-features");
    scratch.write(
        "subrosa.toml",
        &format!(
            "[workspace]\nmembers = [\"util\", \"app\", \"mac\", \"gen\"]\n\n[toolchain]\nchannel = \"{}\"\n",
            pinned::channel()
        ),
    );
    scratch.write(
        "gen/subrosa.toml",
        "[package]\nname = \"gen\"\n\n[features]\nextra = []\n",
    );
    scratch.write("gen/src/lib.rs", "");
    scratch.write(
        "mac/subrosa.toml",
        "[package]\nname = \"mac\"\n\n[deps]\ngen = true\n\n[features]\nextra = [\"gen/extra\"]\n\n\
         [crates.mac]\nkind = \"proc-macro\"\npath = \"src/lib.rs\"\n",
    );
    scratch.write("mac/src/lib.rs", "");
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nutil = true\ngen = true\nmac = [\"extra\"]\n",
    );
    let output = scratch.sr(&["build", "--plan", "--format", "json", "--workspace"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    // The role and the features of each unit of `gen`.
    let mut units: Vec<(String, Vec<String>)> = (records(&stdout, "unit").into_iter().map(Json::parse))
        .filter(|unit| unit.get("package").text() == "gen")
        .map(|unit| {
            let features = unit
                .get("features")
                .items()
                .iter()
                .map(|feature| feature.get("name").text().to_owned());
            (unit.get("role").text().to_owned(), features.collect())
        })
        .collect();
    units.sort_unstable();
    assert_eq!(
        units,
        [
            ("host".to_owned(), vec!["extra".to_owned()]),
            ("target".to_owned(), Vec::new())
        ]
    );
}

/// Contract: the test of a first-party proc macro is a program of the project, so it takes the `debug` of its profile,
/// as each other test does. The proc macro itself is a host unit, so it takes the `debug` of the host. Catches a test of
/// a proc macro with no debug information, which ignores the declared `debug` of the profile (the plan-only oracle of
/// 11.15, wasmtime `pulley-macros`). Oracle: the unit graph of the pinned Cargo (`--unit-graph`) for this fixture as
/// Cargo manifests, by hand: the test of `mac` takes `debuginfo` 2, as the test profile of Cargo gives it.
#[test]
fn the_test_of_a_proc_macro_takes_the_debug_information_of_its_profile() {
    let scratch = Scratch::new("macro-test-debug");
    scratch.write(
        "subrosa.toml",
        &format!(
            "[workspace]\nmembers = [\"util\", \"app\", \"mac\"]\n\n[toolchain]\nchannel = \"{}\"\n",
            pinned::channel()
        ),
    );
    scratch.write(
        "mac/subrosa.toml",
        "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\npath = \"src/lib.rs\"\n",
    );
    scratch.write("mac/src/lib.rs", "#[test]\nfn expands() {}\n");
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nutil = true\nmac = true\n",
    );
    let output = scratch.sr(&["build", "--plan", "--format", "json", "--kind", "test", "--workspace"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let units: Vec<Json> = records(&stdout, "unit").into_iter().map(Json::parse).collect();
    // The `-C debuginfo` of each compile of `mac`, and whether it is the test.
    let mut debug: Vec<(bool, String)> = (records(&stdout, "action").into_iter().map(Json::parse))
        .filter(|action| action.get("run") == &Json::Bool(false))
        .filter_map(|action| {
            let unit = units.iter().find(|unit| unit.get("index") == action.get("unit"))?;
            let args = action.get("args").items();
            let level = (args.iter()).find_map(|arg| arg.text().strip_prefix("debuginfo="))?;
            (unit.get("package").text() == "mac").then(|| (unit.get("test") == &Json::Bool(true), level.to_owned()))
        })
        .collect();
    debug.sort_unstable();
    assert_eq!(debug, [(false, "0".to_owned()), (true, "2".to_owned())]);
}

/// Contract: when two crates give one final file, one crate places it. A
/// binary comes before a `cdylib`, and of two binaries, the binary of the package whose name sorts first places it.
/// SR5053 names the file, the crate that places it, and the crate whose file stays in the store, also on a warm build.
/// The JSON holds one `artifact` record for each path. A warm no-op, and an edit of the crate whose file stays in the
/// store, write nothing into `target/`. On MSVC, the binary also places its PDB, which a `cdylib` of its name gives
/// too. The binary `Tool` of `d` gives the file of `tool` on a volume that ignores case (APFS and NTFS by default), so
/// there SR5053 names it too. On a volume that keeps case (Linux), it places a file of its own with no line, as Cargo
/// does. Catches two copies that race for one path or for two spellings of one file, a file of the crate that the rule
/// does not take, a build that writes the file again, two records of one path, and a warning that a warm build drops.
/// Oracle: the rule above, the output of each binary (the name of its package), and the PDB beside the binary
/// of `b` in the store. Cargo warns `output filename collision` for each such path (`BuildRunner::check_collisions`,
/// 3960fa6). It compares paths by their bytes, so on APFS it keeps one binary of `tool` and `Tool` with no line.
#[test]
fn one_crate_places_a_final_file_that_two_crates_give() {
    let scratch = Scratch::new("shared");
    let root = format!(
        "[workspace]\nmembers = [\"a\", \"b\", \"c\", \"d\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    // The library of `a` is a `cdylib` of the name of the binaries, and its package sorts first.
    scratch.write(
        "a/subrosa.toml",
        "[package]\nname = \"a\"\n\n[crates.tool]\nkind = \"cdylib\"\npath = \"src/tool.rs\"\n",
    );
    scratch.write(
        "a/src/tool.rs",
        "#[unsafe(no_mangle)]\npub extern \"C\" fn tool() -> u32 {\n    7\n}\n",
    );
    for (package, name) in [("b", "tool"), ("c", "tool"), ("d", "Tool")] {
        scratch.write(
            &format!("{package}/subrosa.toml"),
            &format!("[package]\nname = \"{package}\"\n"),
        );
        let main = format!("fn main() {{\n    println!(\"{package}\");\n}}\n");
        scratch.write(&format!("{package}/src/bin/{name}.rs"), &main);
    }
    let debug = scratch.0.join("target/debug");
    // The SR5053 warnings and the `artifact` records of a build, each with the name of its file, sorted.
    let build = || {
        let built = scratch.sr(&["build", "--format", "json"]);
        let stdout = String::from_utf8(built.stdout).unwrap();
        assert_eq!(built.status.code(), Some(0), "{stdout}");
        let debug = fs::canonicalize(&debug).unwrap();
        let name = |path: &str| {
            let path = fs::canonicalize(path).unwrap();
            path.strip_prefix(&debug).unwrap().to_string_lossy().into_owned()
        };
        let mut warnings: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .filter(|record| record.get("code").text() == "SR5053")
            .map(|record| {
                let message = record.get("message").text();
                let path = message.strip_prefix("two crates give the final file `").unwrap();
                let notes = record.get("notes").texts().join(" · ");
                format!("{} · {notes}", name(path.strip_suffix('`').unwrap()))
            })
            .collect();
        warnings.sort();
        let mut artifacts: Vec<String> = (records(&stdout, "artifact").into_iter().map(Json::parse))
            .map(|record| {
                let path = name(record.get("path").text());
                format!("{path} {} {}", record.get("crate").text(), record.get("kind").text())
            })
            .collect();
        artifacts.sort();
        (warnings, artifacts)
    };
    let [exe, upper] = ["tool", "Tool"].map(|name| format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let dll = format!("{}tool{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    let [b, c, d, a] = [
        ("tool", "bin", "b"),
        ("tool", "bin", "c"),
        ("Tool", "bin", "d"),
        ("tool", "cdylib", "a"),
    ]
    .map(|(krate, kind, package)| format!("crate `{krate}` ({kind}) of package `{package}`"));
    // APFS and NTFS ignore case by default, so there `Tool` names the file of `tool`. A Linux file system keeps case.
    let folds = !cfg!(target_os = "linux");
    let kept = |file: &str, krate: &str| format!("{file} · {b} places it · {krate} keeps its file in the store");
    let mut warnings = vec![kept(&exe, &c)];
    let mut artifacts = vec![format!("{dll} tool cdylib"), format!("{exe} tool bin")];
    if folds {
        warnings.push(kept(&exe, &d));
    } else {
        artifacts.push(format!("{upper} Tool bin"));
    }
    // An MSVC target builds on NTFS.
    if cfg!(target_env = "msvc") {
        warnings.extend([&a, &c, &d].map(|krate| kept("tool.pdb", krate)));
        artifacts.extend(["tool.dll.lib tool cdylib".to_owned(), "tool.pdb tool bin".to_owned()]);
    }
    warnings.sort();
    artifacts.sort();
    assert_eq!(build(), (warnings.clone(), artifacts.clone()));
    let run = |name: &str| String::from_utf8(Command::new(debug.join(name)).output().unwrap().stdout).unwrap();
    // What `Tool` runs: the binary of `b` where case folds, else the binary of `d`.
    let of_d = |text: &str| if folds { "b\n".to_owned() } else { text.to_owned() };
    assert_eq!((run(&exe), run(&upper)), ("b\n".to_owned(), of_d("d\n")));
    if cfg!(target_env = "msvc") {
        let placed = fs::read(debug.join(&exe)).unwrap();
        let beside = (scratch.outputs().into_iter())
            .find(|dir| fs::read(dir.join(&exe)).is_ok_and(|bytes| bytes == placed))
            .map(|dir| fs::read(dir.join("tool.pdb")).unwrap());
        assert_eq!(beside, Some(fs::read(debug.join("tool.pdb")).unwrap()));
    }

    let files = || {
        let mut files: Vec<_> = (fs::read_dir(&debug).unwrap())
            .map(|entry| {
                let entry = entry.unwrap();
                let metadata = entry.metadata().unwrap();
                let identity = file_identity(&metadata);
                (entry.file_name(), identity, metadata.modified().unwrap())
            })
            .collect();
        files.sort();
        files
    };
    let before = files();
    assert_eq!(build(), (warnings.clone(), artifacts.clone()));
    assert_eq!(files(), before, "a warm no-op wrote `target/`");
    scratch.write("c/src/bin/tool.rs", "fn main() {\n    println!(\"c, edited\");\n}\n");
    scratch.write("d/src/bin/Tool.rs", "fn main() {\n    println!(\"d, edited\");\n}\n");
    assert_eq!(build(), (warnings, artifacts));
    // Where case keeps, the edit of `d` writes the file of `d` alone.
    let others = |files: Vec<(std::ffi::OsString, _, _)>| -> Vec<_> {
        (files.into_iter())
            .filter(|(name, ..)| name.to_str() != Some(upper.as_str()))
            .collect()
    };
    assert_eq!(
        (others(files()), run(&exe), run(&upper)),
        (others(before), "b\n".to_owned(), of_d("d, edited\n")),
        "an edit of `c` or `d` wrote `target/`"
    );
}

/// Contract: a build script that runs `$CARGO metadata` gets the answer of subrosa from the facts of the view.
/// The tests of `util` need the binary of `tool`, so the facts hold an artifact need. Catches facts that
/// subrosa as `$CARGO` cannot read: an artifact need that gives its dependency a second `target`. Oracle: the fixture, by
/// hand: `util` and `app` are the members that `--no-deps` lists.
#[test]
fn a_build_script_that_runs_cargo_metadata_gets_the_answer_of_sr() {
    let scratch = Scratch::new("cargo-metadata");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &root.replace("\"app\"]", "\"app\", \"tool\"]"));
    scratch.write("tool/subrosa.toml", "[package]\nname = \"tool\"\n");
    scratch.write("tool/src/main.rs", "fn main() {}\n");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[test-deps]\ntool = { artifact = \"bin\" }\n",
    );
    let script = "fn main() {\n    let output = std::process::Command::new(std::env::var_os(\"CARGO\").unwrap())\n        \
                  .args([\"metadata\", \"--format-version\", \"1\", \"--no-deps\"])\n        .output()\n        .unwrap();\n    \
                  let stdout = String::from_utf8(output.stdout).unwrap();\n    \
                  assert!(output.status.success(), \"{}\", String::from_utf8_lossy(&output.stderr));\n    \
                  assert!(stdout.contains(\"\\\"name\\\":\\\"util\\\"\") && stdout.contains(\"\\\"name\\\":\\\"app\\\"\"), \"{stdout}\");\n}\n";
    scratch.write("util/build.rs", script);
    let built = scratch.sr(&["build", "-p", "util"]);
    assert_eq!(built.status.code(), Some(0));
}

/// Contract: a context that `sr check --all-contexts` adds compiles with no incremental slot, and the request of
/// `sr check` keeps a slot for each member, as under Cargo. Catches a slot for each unit of each context. Oracle: the
/// contract above, by hand.
#[test]
fn an_added_context_compiles_with_no_slot() {
    let scratch = Scratch::new("contexts");
    let slots = || -> Vec<String> {
        let Ok(workspaces) = fs::read_dir(scratch.0.join("store/incr-v1")) else {
            return Vec::new();
        };
        let mut slots: Vec<String> = (workspaces
            .flat_map(|workspace| fs::read_dir(workspace.unwrap().path()).unwrap()))
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().unwrap().is_dir())
        .map(|entry| entry.file_name().into_string().unwrap())
        .filter(|name| !name.ends_with(".libraries"))
        .map(|name| name.split_once('-').unwrap().1.to_owned())
        .collect();
        slots.sort();
        slots
    };
    for (args, kept) in [
        (&["check", "--all-contexts"][..], &[][..]),
        (&["check"], &["check", "check"]),
    ] {
        let checked = scratch.sr(args);
        assert_eq!(checked.status.code(), Some(0));
        assert_eq!(slots(), kept, "{args:?}");
    }
}

/// Contract: `sr test` links each example to prove that it links, so a link error fails it,
/// as it fails `cargo test`. Its result keeps no binary, so a later `sr run --example` links the example again and runs
/// it. Catches a link error that passes, and a run of an example from a result with no binary. Oracle: D2 and the
/// outcome of `cargo test` for a symbol that no library defines, by hand.
#[test]
fn an_example_that_sr_test_links_keeps_no_binary() {
    let scratch = Scratch::new("examples");
    scratch.write("app/examples/demo.rs", "fn main() {\n    println!(\"demo\");\n}\n");
    let broken = "unsafe extern \"C\" {\n    fn sr_no_such_symbol();\n}\n\n\
                  fn main() {\n    unsafe { sr_no_such_symbol() }\n}\n";
    scratch.write("app/examples/broken.rs", broken);
    age(&scratch.0);
    let failed = scratch.command(&["test"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&failed.stderr);
    let refused = "error[SR5003]: build failed · 1 crate had errors (broken)";
    assert_eq!(
        (failed.status.code(), stderr.contains(refused)),
        (Some(1), true),
        "{stderr}"
    );
    fs::remove_file(scratch.0.join("app/examples/broken.rs")).unwrap();
    let tested = scratch.command(&["test"]).output().unwrap();
    assert_eq!(
        tested.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&tested.stderr)
    );
    let ran = scratch
        .command(&["run", "-p", "app", "--example", "demo"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert_eq!(
        (ran.status.code(), String::from_utf8_lossy(&ran.stdout)),
        (Some(0), "demo\n".into()),
        "{stderr}"
    );
}

/// Contract: `sr test` places each test binary in `target/debug/deps/` with no new blocks when the store is on its
/// volume: a clone where the volume clones, else a read-only hard link to its file in the store. A binary that a test
/// runs (`CARGO_BIN_EXE_<name>`) takes no new blocks either, and the user can change it: a clone, else a writable hard
/// link. A write through the link reaches no later run: the next `sr test` links the test binary again and runs it. A
/// clone is a writable file of its own, and the next run places the file of the store again. macOS (APFS) takes the
/// clone, and the Linux lanes (ext4) take the link. Catches a copy of each test binary in `target/`, a writable link of
/// a test binary, a copy of a binary that a test runs, and a run of a binary that a write through its link changed.
/// Oracle: the contract above, by hand, and the volume by a probe that is not subrosa ([`clones`]).
#[cfg(unix)]
#[test]
fn a_test_binary_shares_the_blocks_of_the_store() {
    use std::{
        io::Write,
        os::unix::fs::{MetadataExt, PermissionsExt},
    };
    let scratch = Scratch::new("shared");
    let runs = "#[test]\nfn runs() {\n    \
                assert!(std::process::Command::new(env!(\"CARGO_BIN_EXE_app\")).status().unwrap().success());\n}\n";
    scratch.write("app/tests/flow.rs", runs);
    let manifest = "[package]\nname = \"app\"\n\n[deps]\nutil = true\n\n\
                    [crates.flow]\nkind = \"test\"\npath = \"tests/flow.rs\"\n";
    scratch.write("app/subrosa.toml", manifest);
    age(&scratch.0);
    let test = || {
        let output = scratch.command(&["test"]).output().unwrap();
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let (code, stderr) = test();
    assert_eq!(code, Some(0), "{stderr}");
    let deps = scratch.0.join("target/debug/deps");
    let binary = (fs::read_dir(&deps).unwrap().map(|entry| entry.unwrap().path()))
        .find(|path| path.file_name().unwrap().to_str().unwrap().starts_with("flow-"))
        .unwrap();
    let (exe, placed) = (
        fs::metadata(scratch.0.join("target/debug/app")).unwrap(),
        fs::metadata(&binary).unwrap(),
    );
    let linked = !clones(&scratch.0);
    assert_eq!((exe.nlink() > 1, exe.mode() & 0o200), (linked, 0o200));
    assert_eq!((placed.nlink() > 1, placed.mode() & 0o222 == 0), (linked, linked));
    // A tool that writes the test binary in place makes it writable first.
    let mut permissions = placed.permissions();
    permissions.set_mode(permissions.mode() | 0o200);
    fs::set_permissions(&binary, permissions).unwrap();
    let mut file = fs::OpenOptions::new().append(true).open(&binary).unwrap();
    file.write_all(b"written").unwrap();
    drop(file);
    let (code, stderr) = test();
    assert_eq!(code, Some(0), "{stderr}");
    let again = fs::metadata(&binary).unwrap();
    assert_eq!(
        (again.ino() == placed.ino(), again.nlink() > 1, again.len()),
        (false, linked, placed.len())
    );
}

/// Contract (revision of 2026-11-24): on a volume that cannot clone, one path in `target/` holds the writable hard link
/// of a final file, and a second worktree of the same files takes a copy. So a change by the user in one worktree
/// reaches no file of the other worktree. A removed final file takes its link again, and no action runs. A write
/// through the link shows in the stat of the file of the store, so the next build of each worktree links the binary
/// again and reuses each other result. On a volume that clones, each worktree takes a clone, and no write reaches the
/// store. Catches a link that two worktrees share, a link that runs again for a removed file, and a second worktree
/// that takes a file that the first one changed. Oracle: the contract above, by hand, and the volume by a probe that is
/// not subrosa ([`clones`]).
#[test]
fn one_worktree_links_a_final_file_and_another_copies_it() {
    let scratch = Scratch::new("held");
    age(&scratch.0);
    let other = scratch.0.join("other");
    for file in [
        "subrosa.toml",
        "util/subrosa.toml",
        "util/src/lib.rs",
        "app/subrosa.toml",
        "app/src/main.rs",
    ] {
        fs::create_dir_all(other.join(file).parent().unwrap()).unwrap();
        fs::copy(scratch.0.join(file), other.join(file)).unwrap();
    }
    age(&other);
    let build = |root: &Path| {
        let output = scratch.command(&["build"]).current_dir(root).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        summary(&output)
    };
    let exe = format!("target/debug/app{}", std::env::consts::EXE_SUFFIX);
    let (first, second) = (scratch.0.join(&exe), other.join(&exe));
    let run = |path: &PathBuf| Command::new(path).output().unwrap().stdout;
    assert_eq!(build(&scratch.0), "profile=dev · 2 compiled, 0 reused\n");
    assert_eq!(build(&other), "profile=dev · 0 compiled, 2 reused\n");
    let bytes = fs::read(&first).unwrap();
    assert_eq!(fs::read(&second).unwrap(), bytes);

    // A removed final file comes back with no action.
    fs::remove_file(&first).unwrap();
    assert_eq!(build(&scratch.0), "profile=dev · 0 compiled, 2 reused\n");
    assert_eq!(fs::read(&first).unwrap(), bytes);

    // The user changes the file of the first worktree in place. The file of the second worktree is its own.
    fs::write(&first, b"changed").unwrap();
    assert_eq!(fs::read(&second).unwrap(), bytes);
    let linked = !clones(&scratch.0);
    let relinked = match linked {
        true => "profile=dev · 1 compiled, 1 reused\n",
        false => "profile=dev · 0 compiled, 2 reused\n",
    };
    // The second worktree does not take the changed file of the store: it links the binary again.
    assert_eq!(build(&other), relinked);
    assert_eq!(run(&second), b"hi\n");
    // The first worktree takes the binary that the second one linked.
    assert_eq!(build(&scratch.0), "profile=dev · 0 compiled, 2 reused\n");
    assert_eq!((run(&first), run(&second)), (b"hi\n".to_vec(), b"hi\n".to_vec()));
    // The first worktree holds the link again, so a write there reaches no file of the second worktree.
    let held = fs::read(&second).unwrap();
    fs::write(&first, b"changed").unwrap();
    assert_eq!(fs::read(&second).unwrap(), held);
}

/// GNU tar and the layers of an image keep whole seconds, and the plain time of a zip keeps two. A store that comes
/// back from such an archive still holds its programs, so the next build links none. A write through the link of a
/// final file still counts, also when it keeps the length of the file and comes in the second of the link.
/// Catches a seal that no archive gives back, after which each program linked again, and a seal that hides a write.
/// Oracle: the round trip through the form of GNU tar, and the line that the source prints.
#[test]
fn a_store_from_an_archive_with_whole_seconds_links_no_program() {
    let scratch = Scratch::new("restored");
    let app = scratch.0.join("target/debug").join(exe("app"));
    let built = |counts: &str| {
        let output = scratch.sr(&["build"]);
        assert_eq!(summary(&output), format!("profile=dev · {counts}\n"));
        assert_eq!(run(&app), b"hi\n");
    };
    built("2 compiled, 0 reused");
    let mut bytes = fs::read(&app).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&app, bytes).unwrap();
    // A clone is a file of its own, so the write reached no file of the store.
    built(match clones(&scratch.0) {
        true => "0 compiled, 2 reused",
        false => "1 compiled, 1 reused",
    });
    let tar = |args: &[&str]| {
        let status = Command::new("tar").args(args).current_dir(&scratch.0).status().unwrap();
        assert!(status.success(), "tar {args:?}");
    };
    // The `tar` of macOS and of Windows gives this form another name.
    let form = if cfg!(target_os = "linux") { "gnu" } else { "gnutar" };
    // The flush of the last build removes its mark after that build ends. `tar` fails when a file goes while it reads.
    super::flushed::flushed(&scratch.0.join("store"));
    tar(&["--format", form, "-cf", "store.tar", "store"]);
    for dir in ["store", "target"] {
        fs::remove_dir_all(scratch.0.join(dir)).unwrap();
    }
    tar(&["-xf", "store.tar"]);
    built("0 compiled, 2 reused");
    for file in (scratch.outputs().iter()).flat_map(|dir| fs::read_dir(dir).unwrap().flatten()) {
        let time = file.metadata().unwrap().modified().unwrap();
        let seconds = time.duration_since(UNIX_EPOCH).unwrap().as_secs();
        let even = fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(seconds - seconds % 2));
        fs::set_times(file.path(), even).unwrap();
    }
    fs::remove_dir_all(scratch.0.join("target")).unwrap();
    built("0 compiled, 2 reused");
}

/// Contract (decision of 2026-11-24): `sr build` places each library file that a compile
/// reads in `target/debug/` with no new blocks when the store is on its volume: an `rlib`, a `dylib`, and a proc macro.
/// Each one is a clone where the volume clones, else a read-only hard link to its file in the store. A write through
/// the link reaches no later compile: the next build compiles that library again before a crate loads it, and places
/// the file again. A clone is a writable file of its own, and the next build places the file of the store again.
/// Catches a copy of each library in `target/` (1.95 GiB on bevy on ext4), a writable
/// link of a file that a compile reads, and a compile that loads a proc macro that a write through its link changed,
/// which fails. Oracle: the contract above, by hand, and the volume by a probe that is not subrosa ([`clones`]).
#[cfg(unix)]
#[test]
fn a_library_in_target_shares_the_blocks_of_the_store() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let scratch = Scratch::new("library");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write(
        "subrosa.toml",
        &root.replace("[\"util\", \"app\"]", "[\"util\", \"app\", \"mac\", \"both\"]"),
    );
    scratch.write(
        "mac/subrosa.toml",
        "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
    );
    let shout = "#[proc_macro]\npub fn shout(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
                 \"\\\"HI\\\"\".parse().unwrap()\n}\n";
    scratch.write("mac/src/lib.rs", shout);
    scratch.write(
        "both/subrosa.toml",
        "[package]\nname = \"both\"\n\n[crates.both]\nkind = \"lib\"\ncrate-type = [\"rlib\", \"dylib\"]\n",
    );
    scratch.write("both/src/lib.rs", "pub fn answer() -> u8 {\n    42\n}\n");
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nutil = true\nmac = true\n",
    );
    let main = "fn main() {\n    println!(\"{} {}\", util::greet(), mac::shout!());\n}\n";
    scratch.write("app/src/main.rs", main);
    age(&scratch.0);
    let build = || {
        let output = scratch.sr(&["build"]);
        assert_eq!(output.status.code(), Some(0));
        summary(&output)
    };
    assert_eq!(build(), "profile=dev · 4 compiled, 0 reused\n");
    let debug = scratch.0.join("target/debug");
    let dynamic = |name: &str| format!("{}{name}{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    let linked = !clones(&scratch.0);
    for name in ["libboth.rlib".to_owned(), dynamic("both"), dynamic("mac")] {
        let placed = fs::metadata(debug.join(&name)).unwrap();
        assert_eq!(
            (placed.nlink() > 1, placed.mode() & 0o222 == 0),
            (linked, linked),
            "{name}"
        );
    }
    // A tool that writes the proc macro in place makes it writable first.
    let mac = debug.join(dynamic("mac"));
    let placed = fs::metadata(&mac).unwrap();
    let mut permissions = placed.permissions();
    permissions.set_mode(permissions.mode() | 0o200);
    fs::set_permissions(&mac, permissions).unwrap();
    fs::write(&mac, b"changed").unwrap();
    // The next compile of `app` loads the proc macro. Through a link, the build compiles the proc macro again first.
    scratch.write("app/src/main.rs", &main.replace("{} {}", "{} {}!"));
    let again = match linked {
        true => "profile=dev · 2 compiled, 2 reused\n",
        false => "profile=dev · 1 compiled, 3 reused\n",
    };
    assert_eq!(build(), again);
    let restored = fs::metadata(&mac).unwrap();
    assert_eq!(
        (
            restored.ino() == placed.ino(),
            restored.nlink() > 1,
            restored.mode() & 0o222 == 0,
            restored.len()
        ),
        (false, linked, linked, placed.len())
    );
    let ran = Command::new(debug.join("app")).output().unwrap();
    assert_eq!(ran.stdout, b"hi HI!\n");
}

/// Each split debug file that the ELF file `binary` names, in the order of its units: the path of the file, and the
/// DWO ID that the unit of the binary holds for it. `readelf` of binutils reads the names, so no code of subrosa does.
/// A relative name starts at `root`, the directory of each compile.
#[cfg(target_os = "linux")]
fn split_names(binary: &Path, root: &Path) -> Vec<(PathBuf, String)> {
    let dump = Command::new("readelf")
        .arg("--debug-dump=info")
        .arg(binary)
        .output()
        .unwrap();
    assert!(dump.status.success(), "{}", String::from_utf8_lossy(&dump.stderr));
    let text = String::from_utf8_lossy(&dump.stdout);
    let value = |line: &str| line.rsplit_once(": ").unwrap().1.trim().to_owned();
    let mut names = Vec::new();
    let mut name = None;
    for line in text.lines() {
        if line.contains("DW_AT_GNU_dwo_name") {
            name = Some(root.join(value(line)));
        } else if line.contains("DW_AT_GNU_dwo_id")
            && let Some(name) = name.take()
        {
            names.push((name, value(line)));
        }
    }
    names
}

/// Contract (revision of 2026-11-24): on Linux, a compile through an incremental slot keeps its debug information in
/// `.dwo` files, as each other compile, so no link copies the debug information of a member into its binary. Each
/// object names its `.dwo` file in the directory of its unit in the store, and that directory holds a file of that name
/// with the same DWO ID. This holds after a cold build, after an edit, where rustc reuses each object of an unchanged
/// module under the name of its first session, and after an undo, which the store answers. The directory keeps a file
/// only while an output directory or the state of a slot holds it. So after a sweep that removes each slot, the binary
/// of the current build of a live workspace finds each file (disk spec D7). The test holds the activity lock of the
/// workspace for that sweep, as a command that runs there. The sweep that removes each output directory removes each
/// file. Catches a binary that holds the debug information of each member, a reused object whose name names no file, a
/// name that an undo or the removal of a slot loses, and split debug files that no sweep removes. The compile of an edit
/// shares these files, so the test also catches one that writes in a file of the result before it. Oracle: `readelf` of
/// binutils on the binary and on each `.dwo` file, for the name and the DWO ID of each unit.
#[cfg(target_os = "linux")]
#[test]
fn a_slot_unit_keeps_its_debug_information_in_split_files_that_each_name_finds() {
    let scratch = Scratch::new("split");
    scratch.write("util/src/lib.rs", "mod a;\nmod b;\npub use a::fa;\npub use b::fb;\n");
    let fa = "pub fn fa(x: u32) -> u32 {\n    let y = x + 1;\n    y * 2\n}\n";
    scratch.write("util/src/a.rs", fa);
    scratch.write(
        "util/src/b.rs",
        "pub fn fb(x: u32) -> u32 {\n    let z = x + 3;\n    z * 5\n}\n",
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{}\", util::fa(1) + util::fb(2));\n}\n",
    );
    age(&scratch.0);
    let binary = scratch.0.join("target/debug/app");
    // Builds, and gives the report and each name of the binary. Each name names a file that holds its DWO ID.
    let build = || {
        let output = scratch.sr(&["build"]);
        assert_eq!(output.status.code(), Some(0));
        let names = split_names(&binary, &scratch.0);
        for (path, id) in &names {
            let held: Vec<String> = (split_names(path, &scratch.0).into_iter()).map(|(_, id)| id).collect();
            assert_eq!(held, std::slice::from_ref(id), "{}", path.display());
        }
        let files: Vec<String> = (names.iter())
            .map(|(path, _)| path.file_name().unwrap().to_str().unwrap().to_owned())
            .collect();
        (summary(&output), names, files)
    };
    let (report, first, files) = build();
    assert_eq!(report, "profile=dev · 2 compiled, 0 reused\n");
    // The binary holds the debug information of no member: each unit of `util` and of `app` names a `.dwo` file.
    for member in ["util-", "app."] {
        assert!(files.iter().any(|file| file.starts_with(member)), "{member}: {files:?}");
    }

    // An edit of one module: rustc compiles its unit again, and reuses each other object under its first name.
    let bytes = || -> Vec<Vec<u8>> { first.iter().map(|(path, _)| fs::read(path).unwrap()).collect() };
    let before = bytes();
    scratch.write("util/src/a.rs", &fa.replace("x + 1", "x + 7"));
    let (report, second, _) = build();
    assert_eq!(report, "profile=dev · 2 compiled, 0 reused\n");
    assert!(bytes() == before, "the edit changed a file of the first build");
    let reused = second.iter().filter(|name| first.contains(name)).count();
    let again = first.iter().filter(|name| !second.contains(name)).count();
    assert!(reused > 0 && again > 0, "{first:?}\n{second:?}");

    // The store answers the undo and the edit again, and each binary finds each of its files.
    scratch.write("util/src/a.rs", fa);
    let (report, undone, _) = build();
    assert_eq!(
        (report.as_str(), &undone),
        ("profile=dev · 0 compiled, 2 reused\n", &first)
    );
    scratch.write("util/src/a.rs", &fa.replace("x + 1", "x + 7"));
    let (report, redone, _) = build();
    assert_eq!(
        (report.as_str(), &redone),
        ("profile=dev · 0 compiled, 2 reused\n", &second)
    );

    // Complete the last build's flush before checking which links the workspace alone retains.
    super::flushed::flushed(&scratch.0.join("store"));
    // A sweep removes each slot. The binary of the current build of a live workspace keeps each of its files.
    let sweep = || {
        assert_eq!(
            scratch.sr(&["store", "gc", "--set", "store-size=0"]).status.code(),
            Some(0)
        )
    };
    let live = super::live(&scratch, &scratch.0);
    sweep();
    drop(live);
    for (path, id) in &second {
        let held: Vec<String> = (split_names(path, &scratch.0).into_iter()).map(|(_, id)| id).collect();
        assert_eq!(held, std::slice::from_ref(id), "{}", path.display());
    }
    // With no root, a sweep removes each output directory. Each file then has no other name, and the sweep removes it.
    assert_eq!(scratch.sr(&["clean"]).status.code(), Some(0));
    sweep();
    for (path, _) in first.iter().chain(&second) {
        assert!(!path.exists(), "{}", path.display());
    }
}

/// An edit to a binary preserves its unchanged library links. A dependency edit must replace stale links.
/// Recreating the links changes the library inode's change time and invalidates other readers' file observations.
#[cfg(target_os = "linux")]
#[test]
fn editing_a_binary_preserves_its_unchanged_library_links() {
    use std::os::unix::fs::MetadataExt;
    let scratch = Scratch::new("edit-library-links");
    let run = |mark: u32, expected: &str| {
        scratch.write(
            "app/src/main.rs",
            &format!("fn main() {{ println!(\"{{}} {mark}\", util::greet()); }}\n"),
        );
        let output = scratch.sr(&["run", "-p", "app"]);
        assert_eq!(
            (output.status.code(), output.stdout.as_slice()),
            (Some(0), expected.as_bytes())
        );
    };
    run(1, "hi 1\n");
    run(2, "hi 2\n");
    let link = fs::read_dir(scratch.0.join("store/incr-v1"))
        .unwrap()
        .flat_map(|workspace| fs::read_dir(workspace.unwrap().path()).unwrap())
        .map(|entry| entry.unwrap().path())
        .filter(|dir| dir.extension().is_some_and(|ext| ext == "libraries"))
        .flat_map(|dir| fs::read_dir(dir).unwrap())
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name().unwrap().as_encoded_bytes().starts_with(b"libutil")
                && path.extension().is_some_and(|ext| ext == "rlib")
        })
        .expect("app links util through its incremental slot");
    let identity = |meta: fs::Metadata| (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec());
    let held = fs::File::open(&link).unwrap();
    let before = identity(held.metadata().unwrap());
    run(3, "hi 3\n");
    assert_eq!(identity(fs::metadata(&link).unwrap()), before);
    let extra = link.with_file_name("stale.rlib");
    fs::hard_link(&link, &extra).unwrap();
    scratch.write("util/src/lib.rs", "pub fn greet() -> &'static str { \"hello\" }\n");
    run(4, "hello 4\n");
    assert!(!extra.try_exists().unwrap());
    assert_ne!(fs::metadata(link).unwrap().ino(), before.1);
}

/// Contract: an edit keeps each object that it does not change, also in a crate that uses a proc macro. The write rule lets
/// the compile of such a crate link only a file whose access list names its output directory or its slot. Catches an object
/// whose list names only the output directory of an earlier compile: rustc then copies each object at each edit.
/// Oracle: the creation time of a file, which a link keeps and a copy does not.
#[cfg(windows)]
#[test]
fn an_edit_copies_no_object_of_a_crate_that_uses_a_proc_macro() {
    let scratch = Scratch::new("kept-objects");
    scratch.root(&["mac", "app"], "");
    scratch.write(
        "mac/subrosa.toml",
        "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
    );
    let one = "#[proc_macro]\npub fn one(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
               \"1\".parse().unwrap()\n}\n";
    scratch.write("mac/src/lib.rs", one);
    scratch.write("app/subrosa.toml", "[package]\nname = \"app\"\n\n[deps]\nmac = true\n");
    scratch.write("app/src/kept.rs", "pub fn kept() -> u32 {\n    mac::one!()\n}\n");
    // Each object of `app` in the slot, by its digest.
    let objects = |edited: u32| {
        let main = format!("mod kept;\nfn main() {{\n    println!(\"{{}}\", kept::kept() + {edited});\n}}\n");
        scratch.write("app/src/main.rs", &main);
        assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
        let slots = scratch.0.join("store/incr-v1");
        (super::basics::tree(&slots).into_iter())
            .filter(|(name, _)| name.contains("app-") && name.ends_with(".o"))
            .map(|(name, digest)| (digest, file_identity(&fs::metadata(slots.join(name)).unwrap())))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let (first, second) = (objects(1), objects(2));
    let kept: Vec<_> = (first.iter())
        .filter_map(|(digest, made)| Some((made, second.get(digest)?)))
        .collect();
    assert!(!kept.is_empty(), "{first:?} {second:?}");
    assert!(kept.iter().all(|(before, after)| before == after), "{kept:?}");
}

/// An edit in a new worktree reuses unchanged Linux objects and retains their original split debug names.
/// A lost snapshot rebuilds every module. GNU readelf supplies the file name and the required DWARF ID.
#[cfg(target_os = "linux")]
#[test]
fn a_new_worktree_keeps_the_debug_names_of_its_reused_objects() {
    use std::fmt::Write as _;
    let scratch = Scratch::new("split-worktree");
    let [first, second] = ["first", "second"].map(|name| scratch.0.parent().unwrap().join(name));
    let build = |root: &Path, edited: u32| {
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("subrosa.toml"),
            format!(
                "[package]\nname = \"splitdemo\"\n[toolchain]\nchannel = \"{}\"\n",
                pinned::channel()
            ),
        )
        .unwrap();
        let mut main = String::new();
        for n in 0..6 {
            let value = if n == 0 { edited } else { n };
            writeln!(main, "mod m{n};").unwrap();
            fs::write(
                root.join(format!("src/m{n}.rs")),
                format!("#[inline(never)] pub fn value() -> u32 {{ {value} }}\n"),
            )
            .unwrap();
        }
        main.push_str(
            "fn main() { println!(\"{}\", m0::value()+m1::value()+m2::value()+m3::value()+m4::value()+m5::value()); }\n",
        );
        fs::write(root.join("src/main.rs"), main).unwrap();
        let built = scratch.command(&["build"]).current_dir(root).output().unwrap();
        assert_eq!(
            built.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let binary = root.join("target/debug/splitdemo");
        let output = Command::new(&binary).output().unwrap();
        assert_eq!(output.stdout, format!("{}\n", 15 + edited).as_bytes());
        split_names(&binary, root)
    };
    let before = build(&first, 6);
    let after = build(&second, 7);
    assert!(after.iter().any(|entry| before.contains(entry)), "{before:?} {after:?}");
    assert!(
        after.iter().any(|entry| !before.contains(entry)),
        "{before:?} {after:?}"
    );
    subrosa::sys::fs::remove_protected(&first).unwrap();
    let _live = super::live(&scratch, &second);
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    assert_eq!(
        swept.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&swept.stderr)
    );
    for (name, id) in after {
        assert_eq!(split_names(&name, &second), [(name, id)]);
    }
}

/// Contract (Mac library objects): on macOS, a compile that does not link keeps no object beside its archive.
/// The debug map of a binary names each object of a library in its archive, so a debugger finds the source line of a
/// library function there. A build for CI takes no incremental slot, as each dependency of a developer build. Catches a
/// second file of each object of each such library (59.8 MB of the 354.5 MB store of ripgrep), and a binary that lost
/// the debug information of a library. Oracle: the listing of each output directory, and lldb on the final file.
#[cfg(target_os = "macos")]
#[test]
fn a_mac_library_keeps_its_objects_in_its_archive_alone() {
    let scratch = Scratch::new("objects");
    let built = scratch.command(&["build"]).env("CI", "true").output().unwrap();
    assert_eq!(
        built.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let mut archives = 0;
    for dir in scratch.outputs() {
        let names: Vec<String> = (fs::read_dir(&dir).unwrap())
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        let archive = names.iter().any(|name| name.ends_with(".rlib"));
        archives += usize::from(archive);
        assert!(!archive || names.iter().all(|name| !name.ends_with(".o")), "{names:?}");
    }
    assert_eq!(archives, 1);
    finds_greet(&scratch);
}

/// Contract: a debugger finds the lines of a library after an edit of a comment in it. The edit compiles the library into
/// another directory and leaves its objects equal, so the program stays as it was linked. Its debug map then names the
/// earlier directory, which a sweep keeps while the workspace is live. Catches a sweep that removes the directory: no
/// later build brings the lines back, because no input of the program changed. Oracle: lldb on the final file.
#[cfg(target_os = "macos")]
#[test]
fn a_mac_program_keeps_the_library_that_its_debug_map_names() {
    let scratch = Scratch::new("named-library");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let text = fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap();
    scratch.write("util/src/lib.rs", &format!("{text}// edited\n"));
    let edited = scratch.sr(&["build"]);
    assert_eq!(summary(&edited), "profile=dev · 1 compiled, 1 reused\n");
    super::flushed::flushed(&scratch.0.join("store"));
    let live = super::live(&scratch, &scratch.0);
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    assert_eq!(swept.status.code(), Some(0));
    drop(live);
    finds_greet(&scratch);
}

/// Asserts that lldb finds the source of the function `greet` of `util`, which is at line 1 of its file.
#[cfg(target_os = "macos")]
fn finds_greet(scratch: &Scratch) {
    let lookup = Command::new("xcrun")
        .args(["lldb", "--batch", "-o", "image lookup -v -n util::greet"])
        .arg(scratch.0.join("target/debug/app"))
        .output()
        .unwrap();
    let found = String::from_utf8_lossy(&lookup.stdout);
    assert!(
        found.contains("file = \"util/src/lib.rs") && found.contains("decl = lib.rs:1"),
        "{found}"
    );
}

/// A task cannot replace the cache tag, use the link directory, or publish Rust with another spelling.
#[test]
fn declared_products_leave_private_paths_to_the_build() {
    let scratch = Scratch::new("reserved-products");
    for output in [
        "target/CACHEDIR.TAG/child",
        "target/.Subrosa/links/x",
        "target/idl/table.RS",
    ] {
        let task = format!("\n[tasks.emit]\nrun = [\"app\"]\noutputs = [\"{output}\"]\n");
        scratch.root(&["app", "util"], &task);
        let rejected = scratch.sr(&["build", "--workspace", "--plan"]);
        let error = String::from_utf8(rejected.stderr).unwrap();
        assert_eq!(rejected.status.code(), Some(1));
        assert!(error.contains("SR1003") && error.contains(output), "{error}");
    }
}

/// An explicit package needs only its private table. A workspace build also publishes the interface.
/// The next build must retain an edited interface, even when the generator result is still available.
/// An export that omits the private producer breaks the Cargo build or keeps the old table after an edit.
/// A link from a failed producer must not send the next write outside Cargo's private directory.
#[test]
fn a_workspace_generator_protects_user_edits_and_keeps_rust_private() {
    let scratch = Scratch::new("generated-files");
    let task = "\n[tasks.idl]\nrun = [\"emit\", \"public\"]\noutputs = [\"target/idl/app.json\"]\n";
    scratch.root(&["app", "emit"], task);
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[tasks.table]\nrun = [\"emit\", \"table\"]\noutputs = [\"table.rs\"]\n",
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() { print!(\"{}\", include!(concat!(env!(\"OUT_DIR\"), \"/table.rs\"))); }\n",
    );
    scratch.write("app/value", "41");
    scratch.write("emit/subrosa.toml", "[package]\nname = \"emit\"\n");
    scratch.write(
        "emit/src/main.rs",
        r#"use std::{env, fs, io, path::PathBuf};
fn main() -> io::Result<()> {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    if env::args().nth(1).unwrap() == "table" {
        let value = fs::read_to_string("value")?;
        #[cfg(unix)]
        if value == "link" {
            return std::os::unix::fs::symlink(env::current_dir()?.join("foreign.rs"), out.join("table.rs"));
        }
        if !value.is_empty() {
            fs::write(out.join("table.rs"), value.trim())?;
        }
        return Ok(());
    }
    fs::create_dir_all(out.join("target/idl"))?;
    fs::write(out.join("target/idl/app.json"), "{\"version\":1}")
}
"#,
    );
    let product = scratch.0.join("target/idl/app.json");
    let binary = scratch.0.join("target/debug").join(exe("app"));
    let app = ["--format", "json", "build", "-p", "app"];
    assert_eq!(scratch.sr(&app).status.code(), Some(0));
    assert_eq!(run(&binary), b"41");
    assert!(!scratch.0.join("app/table.rs").try_exists().unwrap());
    assert!(!product.try_exists().unwrap());

    scratch.write("app/value", "41\n");
    let equal = scratch.sr(&app);
    assert_eq!(equal.status.code(), Some(0));
    assert_eq!(compiled(&String::from_utf8(equal.stdout).unwrap()), ["emit"]);
    assert_eq!(run(&binary), b"41");

    let build = ["build", "--workspace"];
    let expected = br#"{"version":1}"#;
    fs::create_dir_all(product.parent().unwrap()).unwrap();
    // The first file has matching bytes but belongs to the user. The second is an edit of a generated file.
    for bytes in [expected.as_slice(), b"edited"] {
        fs::write(&product, bytes).unwrap();
        let refused = scratch.sr(&build);
        assert_eq!(refused.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&refused.stderr).contains("SR5013"));
        assert_eq!(fs::read(&product).unwrap(), bytes);
        fs::remove_file(&product).unwrap();
        assert_eq!(scratch.sr(&build).status.code(), Some(0));
        assert_eq!(fs::read(&product).unwrap(), expected);
    }
    let exported = scratch.sr(&["export", "--locked"]);
    assert_eq!(exported.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&exported.stderr).contains("cargo run --locked -p emit --bin emit"));
    let run = |value: &str| {
        scratch.write("app/value", value);
        super::cargo::consumer(&scratch.0, &scratch.0.join("home"))
            .args(["run", "--offline", "--locked", "-p", "app", "--target-dir", "stock"])
            .output()
            .unwrap()
    };
    for value in ["41", "53", ""] {
        let built = run(value);
        if value.is_empty() {
            assert_eq!(built.status.code(), Some(101), "{built:?}");
            assert!(String::from_utf8_lossy(&built.stderr).contains("the generator did not write table.rs"));
        } else {
            assert_eq!(built.status.code(), Some(0), "{built:?}");
            assert_eq!(built.stdout, value.as_bytes());
        }
        assert!(!scratch.0.join("app/table.rs").try_exists().unwrap());
    }
    #[cfg(unix)]
    {
        let linked = run("link");
        assert_eq!(linked.status.code(), Some(101));
        assert!(String::from_utf8_lossy(&linked.stderr).contains("the generator did not write table.rs"));
        let refused = run("67");
        assert_eq!(refused.status.code(), Some(101));
        assert!(!scratch.0.join("app/foreign.rs").try_exists().unwrap());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("table.rs uses a symbolic link in OUT_DIR"));
    }
}
