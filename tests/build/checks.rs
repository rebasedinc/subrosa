//! Nested builds, evidence, and the required checks over contexts.

use super::Scratch;
use super::invariants;
use super::json::Json;
use super::manifest;
use super::obligations;
use super::old_rustc;
use super::owned;
use super::pinned;
use super::records;
use super::sources::{registry_tree, util_lock};
use super::unused_externs;
use super::unused_findings;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// Contract: `--set` gives a key of the root manifest to one run, as if the manifest held it. The next run has the
/// manifest alone, and no file changes. The JSON output names the key and its origin. A key that needs another lock is
/// SR6008, a text with no quotes gives the form with them, and a name that no manifest has is SR1016. `sr package` names
/// the key, because no commit holds it. Catches a run that ignores the key and passes, a key that stays for the next run,
/// and a lock or an archive that a key changes in silence. Oracle: the lint of rustc for the unused variable, and the
/// keys of the manifest, by hand.
#[test]
fn a_key_of_the_manifest_in_set_changes_one_run() {
    let scratch = Scratch::new("set-manifest");
    scratch.write(
        "util/src/lib.rs",
        "pub fn greet() -> &'static str {\n    let unused = 0;\n    \"hi\"\n}\n",
    );
    scratch.lock();
    let files = || ["subrosa.toml", "subrosa.lock"].map(|path| fs::read_to_string(scratch.0.join(path)).unwrap());
    let before = files();
    let run = |args: &[&str]| {
        let output = scratch.sr(args);
        let stderr = String::from_utf8(output.stderr).unwrap().replace("\r\n", "\n");
        (output.status.code(), stderr, String::from_utf8(output.stdout).unwrap())
    };
    let deny = ["--set", "lints.warnings=\"deny\""];
    let checked = |args: &[&str]| run(&[&["check"], args].concat()).0;
    assert_eq!(
        [checked(&[]), checked(&deny), checked(&[])],
        [Some(0), Some(1), Some(0)]
    );
    let (code, _, stdout) = run(&[&["check", "--format", "json"], &deny[..]].concat());
    let record = r#"{"type":"config","key":"lints.warnings","value":"\"deny\"","origin":"--set"}"#;
    assert_eq!((code, stdout.lines().next()), (Some(1), Some(record)), "{stdout}");
    // A key below a quoted name, and one of a table that the manifest holds.
    let target = "target.\"cfg(all())\".rustflags=[\"--cfg\", \"unused\"]";
    let (code, stderr, _) = run(&["check", "--set", target, "--set", "workspace.resolver=\"3\""]);
    let note = "  = note: `--set` adds its keys to this text, so a line can differ from the file\n";
    let told = ["unknown key `resolver`", note].map(|text| stderr.contains(text));
    assert_eq!((code, told), (Some(1), [true, true]), "{stderr}");
    let (code, stderr, _) = run(&["check", "--set", target]);
    assert_eq!((code, stderr.contains("warning[SR1023]")), (Some(0), true), "{stderr}");
    for (key, message) in [
        (
            "lints.warnings=deny",
            "error[SR1016]: `--set lints.warnings=deny` is not one key and one value of TOML\n  = help: write a text in quotes: `--set 'lints.warnings=\"deny\"'`\n",
        ),
        (
            "lint.warnings=\"deny\"",
            "error[SR1016]: `--set lint.warnings`: no such key\n  = help: the keys are: ",
        ),
        (
            "workspace.members=[\"util\"]",
            "error[SR6008]: `subrosa.lock` needs a change, and `--set` forbids it\n",
        ),
    ] {
        let (code, stderr, _) = run(&["check", "--set", key]);
        assert_eq!((code, stderr.contains(message)), (Some(1), true), "{key}\n{stderr}");
    }
    assert_eq!(files(), before);
}

/// A successful check proves which dependencies its compiler used, even after an untracked build script.
/// A later query cannot use that proof. A source edit must replace it.
#[test]
fn a_check_keeps_its_own_evidence_after_an_untracked_script() {
    let scratch = Scratch::new("current-evidence");
    scratch.root(&["subject", "util"], "");
    scratch.write("util/build.rs", super::UNTRACKED);
    scratch.write("util/value.txt", "one");
    scratch.write(
        "subject/subrosa.toml",
        "[package]\nname = \"subject\"\n\n[deps]\nutil = true\n",
    );
    scratch.write(
        "subject/src/main.rs",
        "fn main() { println!(\"{}\", util::greet()); }\n",
    );
    assert_eq!(unused_findings(&scratch, &[]), (Some(0), vec![]));
    assert_eq!(
        Json::parse(&invariants(&scratch, &[])).get("result").text(),
        "unverified"
    );
    scratch.write("subject/src/main.rs", "fn main() {}\n");
    let (status, findings) = unused_findings(&scratch, &[]);
    assert_eq!(status, Some(1));
    let found: Vec<_> = findings
        .iter()
        .map(|[code, message, ..]| (code.as_str(), message.as_str()))
        .collect();
    assert_eq!(
        found,
        [(
            "SR4017 error",
            "dependency `util` of package `subject` is unused in every required context"
        )]
    );
}

/// Contract: a nested build of a member works, by `$CARGO` and by the Cargo of `PATH`, and its warning gives a copyable
/// artifact declaration and its variable. Manifest paths retain spaces. Warnings retain their structure and replay from the store.
/// Changed package facts change the help. A second workspace takes the artifact and each compile from the store, and
/// runs the build script of its own member once. Catches flattened arguments, the consumer used as the producer, a
/// wrong table or variable, unstructured cached warnings, help that does not key the facts it reads, a nested build
/// that no text names, a declaration without the features of the command, a read that Cargo refuses, and a nested build
/// that writes a `Cargo.lock` into a checkout with no Cargo files. Also catches a warning for a question to rustc or
/// for a project of the temporary directory: one script of Polkadot gave 14 warnings for one build (2026-12-28).
/// Oracle: the rules above, the pinned compiler's host, and the fixture library's export, by hand. Cargo gives the
/// variable of `[build-dependencies]` only to the run of a script (`-Z bindeps`), so `env!` fails there.
#[test]
fn a_nested_build_names_its_artifact_need() {
    let scratch = Scratch::new("nested-artifact");
    let host = super::support::host();
    let root = fs::read_to_string(scratch.0.join("subrosa.toml"))
        .unwrap()
        .replace("\"util\", \"app\"", "\"util\", \"app\", \"plugin space\"");
    scratch.write("subrosa.toml", &root);
    let plugin = "[package]\nname = \"plugin\"\nedition = \"2021\"\n\n[features]\nfast = []\n\n\
                  [crates.plugin]\nkind = \"cdylib\"\npath = \"src/lib.rs\"\n";
    scratch.write("plugin space/subrosa.toml", plugin);
    scratch.write(
        "plugin space/src/lib.rs",
        "#[no_mangle]\npub extern \"C\" fn answer() -> u32 { 42 }\n",
    );
    let script = format!(
        "fn main() {{\n    let ran = std::process::Command::new(std::env::var(\"CARGO\").unwrap())\n        \
         .args([\"build\", \"--manifest-path\", \"../plugin space/Cargo.toml\", \"--target\", {host:?}, \
         \"--lib\", \"--release\"]).status().unwrap();\n    \
         println!(\"cargo::rerun-if-changed=build.rs\");\n    assert!(ran.success());\n}}\n"
    );
    scratch.write("util/build.rs", &script);
    let output = scratch.sr(&["build", "-p", "util"]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    for text in [
        "warning[SR5011]: the build script of `util` runs a nested build of Cargo".to_owned(),
        format!("it builds the `cdylib` of `plugin` for `{host}`"),
        "plugin = { artifact = \"cdylib\", target = ".to_owned(),
        "[build-deps]".to_owned(),
        "read its path with `std::env::var(\"CARGO_CDYLIB_FILE_PLUGIN_plugin\")`".to_owned(),
        "it requests Cargo profile `release`. The artifact uses the selected native profile".to_owned(),
    ] {
        assert!(stderr.contains(&text), "missing {text:?}: {stderr}");
    }
    let warning = |expected: &str, reused: bool| {
        let output = scratch.sr(&["build", "-p", "util", "--format", "json"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        let diagnostics: Vec<_> = stdout.lines().filter(|line| line.contains("\"sr\":true")).collect();
        assert_eq!(diagnostics.len(), 1, "{stdout}");
        let diagnostic = Json::parse(diagnostics[0]);
        assert_eq!(diagnostic.get("reused"), &Json::Bool(reused), "{stdout}");
        let message = diagnostic.get("message");
        assert_eq!(message.get("code").get("code").text(), "SR5011");
        assert!(message.get("rendered").text().contains(expected), "{stdout}");
        assert!(
            message
                .get("help")
                .items()
                .iter()
                .any(|help| help.text().contains(expected)),
            "{stdout}"
        );
    };
    warning("CARGO_CDYLIB_FILE_PLUGIN_plugin", true);
    scratch.write("plugin space/subrosa.toml", &plugin.replace("cdylib", "staticlib"));
    warning("CARGO_STATICLIB_FILE_PLUGIN_plugin", false);
    scratch.write("plugin space/subrosa.toml", plugin);
    scratch.write(
        "util/build.rs",
        r#"fn main() {
    let cargo = |args: &[&str], manifest: &str, last: &[&str]| {
        let mut command = std::process::Command::new("cargo");
        command.args(args).args(["--target-dir", &std::env::var("OUT_DIR").unwrap(), "--manifest-path", manifest]);
        assert!(command.args(last).status().unwrap().success());
    };
    let plugin = "../plugin space/Cargo.toml";
    cargo(&["build", "--no-default-features", "--features=fast"], plugin, &[]);
    cargo(&["rustc", "--quiet"], plugin, &["--", "--print", "sysroot"]);
    cargo(&["rustc", "--quiet"], plugin, &["--", "--version"]);
    let probe = std::env::temp_dir().join("probe");
    std::fs::create_dir_all(probe.join("src")).unwrap();
    std::fs::write(probe.join("src/lib.rs"), "").unwrap();
    std::fs::write(probe.join("Cargo.toml"), "[package]\nname = \"probe\"\n\n[workspace]\n").unwrap();
    cargo(&["check"], probe.join("Cargo.toml").to_str().unwrap(), &[]);
}
"#,
    );
    let entry = format!(
        "plugin = {{ artifact = \"cdylib\", target = {host:?}, default-features = false, features = [\"fast\"] }}"
    );
    warning(&entry, false);
    assert!(!scratch.0.join("Cargo.lock").exists());
    let declaration = format!(
        "[package]\nname = \"util\"\nedition = \"2021\"\n\n[build-deps]\nplugin = {{ artifact = \"cdylib\", target = {host:?} }}\n"
    );
    scratch.write("util/subrosa.toml", &declaration);
    scratch.write(
        "util/build.rs",
        r#"fn main() {
    let path = std::env::var("CARGO_CDYLIB_FILE_PLUGIN_plugin").unwrap();
    #[cfg(unix)]
    unsafe {
        use std::ffi::{c_char, c_int, c_void, CString};
        #[cfg_attr(target_os = "linux", link(name = "dl"))]
        extern "C" {
            fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
            fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
            fn dlclose(handle: *mut c_void) -> c_int;
        }
        let library = dlopen(CString::new(path).unwrap().as_ptr(), 2);
        assert!(!library.is_null());
        let answer = dlsym(library, c"answer".as_ptr());
        assert!(!answer.is_null());
        let answer: unsafe extern "C" fn() -> u32 = std::mem::transmute(answer);
        assert_eq!(answer(), 42);
        assert_eq!(dlclose(library), 0);
    }
    #[cfg(windows)]
    unsafe {
        #[link(name = "kernel32")]
        extern "system" {
            fn LoadLibraryW(path: *const u16) -> *mut std::ffi::c_void;
            fn GetProcAddress(handle: *mut std::ffi::c_void, name: *const u8) -> *mut std::ffi::c_void;
            fn FreeLibrary(handle: *mut std::ffi::c_void) -> i32;
        }
        let path: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let library = LoadLibraryW(path.as_ptr());
        assert!(!library.is_null());
        let answer = GetProcAddress(library, b"answer\0".as_ptr());
        assert!(!answer.is_null());
        let answer: unsafe extern "C" fn() -> u32 = std::mem::transmute(answer);
        assert_eq!(answer(), 42);
        assert_ne!(FreeLibrary(library), 0);
    }
    println!("cargo::rerun-if-changed=build.rs");
}
"#,
    );
    let output = scratch.sr(&["build", "-p", "util"]);
    assert_eq!(output.status.code(), Some(0));
    let other = Scratch::new("nested-artifact-other");
    for file in [
        "subrosa.toml",
        "util/subrosa.toml",
        "util/build.rs",
        "util/src/lib.rs",
        "app/subrosa.toml",
        "app/src/main.rs",
        "plugin space/subrosa.toml",
        "plugin space/src/lib.rs",
    ] {
        other.write(file, &fs::read_to_string(scratch.0.join(file)).unwrap());
    }
    let store = format!("store={}", scratch.0.join("store").display());
    let output = other.sr(&["--set", &store, "build", "-p", "util"]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stderr.ends_with("  1 unit compiled · 3 units reused\n"), "{stderr}");
}

/// Contract: after a wrong name of an artifact variable, SR5003 names the variables that the crate gets. The help of
/// rustc names the call of a build script. Catches an error with no correct name. Oracle: the names of Cargo for an
/// alias: `CARGO_BIN_FILE_<DEP>_<name>`, and `CARGO_BIN_DIR_<DEP>` for its directory.
#[test]
fn a_wrong_artifact_variable_gives_the_names_that_the_crate_gets() {
    let scratch = Scratch::new("artifact-names");
    scratch.root(&["app", "encoder"], "");
    scratch.write("encoder/subrosa.toml", "[package]\nname = \"encoder\"\n");
    scratch.write("encoder/src/main.rs", "fn main() {}\n");
    let app = "[package]\nname = \"app\"\n\n[deps]\ntool = { member = \"encoder\", artifact = \"bin:encoder\" }\n";
    scratch.write("app/subrosa.toml", app);
    let program = "fn main() {\n    println!(env!(\"CARGO_BIN_FILE_TOOL\"));\n}\n";
    scratch.write("app/src/main.rs", program);
    let stderr = String::from_utf8(scratch.sr(&["build"]).stderr).unwrap();
    let note = "`app` gets these artifact variables: `CARGO_BIN_DIR_TOOL`, `CARGO_BIN_FILE_TOOL_encoder`";
    assert!(stderr.contains(note), "{stderr}");
}

/// Contract: after `sr fetch`, a build needs no network. The store holds the one package of `subrosa.lock`, and no index
/// of a registry. The lock of Cargo also holds `twig`, because `leaf` names it as `twig?/std`.
/// Catches SR7007 for the warning of a nested build, which resolved the lock of Cargo from that index.
/// Oracle: the help of SR7007, and the two packages by hand.
#[test]
fn a_nested_build_needs_no_index_of_a_registry() {
    let scratch = Scratch::new("nested-offline");
    scratch.root(&["util"], "");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[deps]\nleaf = \"1\"\n",
    );
    scratch.write("util/src/lib.rs", "");
    scratch.write(
        "util/build.rs",
        "fn main() {\n    let _ = std::process::Command::new(\"cargo\").args([\"check\", \"--offline\"]).status();\n}\n",
    );
    scratch.write(
        "subrosa.lock",
        &util_lock(&format!(
            "requires.deps = [{{ key = \"deps.leaf\", version = \"^1\" }}]\n\n\
             [package.\"leaf 1\"]\nversion = \"1.0.0\"\nsha256 = \"{}\"\n",
            "1".repeat(64)
        )),
    );
    let leaf = registry_tree("leaf", '1');
    scratch.write(
        &format!("{leaf}/Cargo.toml"),
        "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n\
         [dependencies]\ntwig = { version = \"1\", optional = true }\n\n[features]\ndefault = [\"twig?/std\"]\n",
    );
    scratch.write(&format!("{leaf}/src/lib.rs"), "");
    let output = scratch.sr(&["build", "--offline"]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(
        stderr.contains("warning[SR5011]: the build script of `util` runs a nested build of Cargo"),
        "{stderr}"
    );
}

/// Contract: a generated wasm runtime uses its builder's actual dependency name.
/// The recipe keeps the host library and builds a cdylib without its host defaults.
/// Catches alias-based recipe matching, a missing cycle guard and a runtime that inherits host defaults or its profile.
/// Oracle: the recipe of substrate-wasm-builder, with the declaration and variable by hand.
#[test]
fn a_nested_build_of_a_builder_crate_gives_its_recipe() {
    let scratch = Scratch::new("nested-builder");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml"))
        .unwrap()
        .replace("\"util\", \"app\"", "\"util\", \"app\", \"builder\"");
    scratch.write("subrosa.toml", &root);
    scratch.write("builder/subrosa.toml", "[package]\nname = \"substrate-wasm-builder\"\n");
    scratch.write(
        "builder/src/lib.rs",
        "pub fn build() {\n    let manifest = std::path::PathBuf::from(std::env::var(\"OUT_DIR\").unwrap()).join(\"wbuild/util/Cargo.toml\");\n    \
        let status = std::process::Command::new(std::env::var(\"CARGO\").unwrap())\n        \
        .args([\"build\", \"--manifest-path\"]).arg(manifest)\n        \
        .args([\"--target\", \"wasm32v1-none\", \"--release\"]).status();\n    assert!(status.is_ok());\n}\n",
    );
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[build-deps]\nrenamed = { package = \"substrate-wasm-builder\" }\n",
    );
    scratch.write("util/build.rs", "fn main() { renamed::build(); }\n");
    let output = scratch.sr(&["--format", "json", "build", "-p", "util"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let record = records(&stdout, "diagnostic")
        .into_iter()
        .map(Json::parse)
        .find(|row| row.get("message").get("code").get("code").text() == "SR5011")
        .unwrap();
    let warning = record.get("message");
    assert_eq!(warning.get("level").text(), "warning");
    assert_eq!(
        warning.get("message").text(),
        "the build script of `util` runs a nested build of Cargo"
    );
    assert!(
        warning
            .get("notes")
            .texts()
            .contains(&"it builds the `cdylib` of `util` for `wasm32v1-none`")
    );
    let kinds = "[crates.util]\nkind = [\"lib\", \"cdylib\"]";
    let profile = "[target.wasm32v1-none]\nprofile = \"release\"";
    let entry = r#"[deps]
util-cdylib = { package = "util", artifact = "cdylib", target = "wasm32v1-none", default-features = false, when = "cfg(not(target_family = \"wasm\"))" }"#;
    let help = warning.get("help").texts();
    assert_eq!(
        help,
        [
            format!("set the library kinds in `util/subrosa.toml`:\n{kinds}"),
            format!("declare the file in `util/subrosa.toml`:\n{entry}"),
            r#"read its path with `env!("CARGO_CDYLIB_FILE_UTIL_CDYLIB_util")`"#.to_owned(),
            format!("set the profile for all crates of this target in the root `subrosa.toml`:\n{profile}"),
        ]
    );
    assert!(!warning.get("notes").texts().iter().any(|line| line.contains("bindeps")));
    let kinds = help[0].split_once('\n').unwrap().1;
    let entry = help[1].split_once('\n').unwrap().1;
    let profile = help[3].split_once('\n').unwrap().1;
    scratch.write("subrosa.toml", &format!("{root}\n{profile}\n"));
    fs::remove_file(scratch.0.join("util/build.rs")).unwrap();
    scratch.write(
        "util/subrosa.toml",
        &format!("[package]\nname = \"util\"\n\n[features]\ndefault = [\"std\"]\nstd = []\n\n{kinds}\n\n{entry}\n"),
    );
    let linked = scratch.0.parent().unwrap().join("linked");
    let host = super::support::linked(&linked, pinned::sysroot(), &["wasm32v1-none"]);
    let key = format!("toolchains.{}={}", pinned::channel(), linked.display());
    let output = scratch.sr(&["--set", &key, "build", "--plan", "-p", "app"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let plan = String::from_utf8(output.stdout).unwrap();
    assert!(plan.contains("util/util cdylib target wasm32v1-none []"), "{plan}");
    assert!(
        plan.contains(&format!("util/util lib target {host} [default, std]")),
        "{plan}"
    );
}

/// Contract: a read-only evidence query validates each unit's current inputs and retains independent results.
/// It returns positive diagnostics with partial lint coverage. Missing facts never become clean verified evidence.
/// Explicit LLVM retains the facts and identity of the compiler component.
/// Catches hidden compilation, stale source or macro facts, context mixing, and lost facts after an unrelated failure.
/// Oracle: this three-crate workspace has one dead function in util. App reads util. Other reads neither crate.
/// The profile and mode are part of each context. Restoring the source restores its earlier valid result without compilation.
#[test]
fn evidence_reads_current_unit_results_and_names_missing_work() {
    let scratch = Scratch::new("evidence");
    scratch.root(&["util", "app", "other"], "");
    let util = "pub fn greet() -> &'static str { include_str!(\"data.txt\") }\nfn unused() {}\n";
    let app = "fn main() { println!(\"{}\", util::greet()); }\n";
    scratch.write("util/src/lib.rs", util);
    scratch.write("util/src/data.txt", "hi");
    scratch.write("app/src/main.rs", app);
    scratch.write("other/subrosa.toml", "[package]\nname = \"other\"\n");
    scratch.write("other/src/lib.rs", "pub fn other() -> u8 { 7 }\n");
    assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
    // The preview probes target cfg before we trace the evidence query.
    assert_eq!(scratch.sr(&["build", "--release", "--plan"]).status.code(), Some(0));
    let lock = fs::read(scratch.0.join("subrosa.lock")).unwrap();
    let trace = scratch.0.join("evidence.trace.json");
    let args = [
        "query",
        "evidence",
        "--release",
        "--mode",
        "build",
        "--format",
        "json",
        "--fact",
        "dead-code",
        "--fact",
        "items",
        "--fact",
        "env-reads",
        "--trace",
        trace.to_str().unwrap(),
    ];
    let read = || {
        let output = scratch.sr(&args);
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(output.stderr, b"");
        let trace = fs::read_to_string(&trace).unwrap();
        let compilers: Vec<_> = ["rustc", "rustc.exe", "clippy-driver", "clippy-driver.exe"]
            .into_iter()
            .filter(|name| trace.contains(&format!("\"name\":\"{name}\",\"cat\":\"process\"")))
            .collect();
        assert_eq!(compilers, Vec::<&str>::new(), "query starts a compiler");
        assert_eq!(fs::read(scratch.0.join("subrosa.lock")).unwrap(), lock);
        let text = String::from_utf8(output.stdout).unwrap();
        let mut records: Vec<Json> = text.lines().map(Json::parse).collect();
        records.sort_by(|a, b| a.get("crate").text().cmp(b.get("crate").text()));
        for record in &records {
            assert_eq!(record.get("type").text(), "evidence");
            assert_eq!(record.get("schema"), &Json::Number(1));
        }
        records
    };
    let summary = |records: &[Json]| -> Vec<(String, bool, Vec<String>, Vec<String>)> {
        records
            .iter()
            .map(|record| {
                let facts = record.get("facts").items();
                (
                    record.get("crate").text().to_owned(),
                    record.get("producer") != &Json::Null,
                    facts
                        .iter()
                        .map(|fact| format!("{}:{}", fact.get("kind").text(), fact.get("coverage").text()))
                        .collect(),
                    facts
                        .iter()
                        .flat_map(|fact| fact.get("diagnostics").items())
                        .map(|diagnostic| diagnostic.get("code").get("code").text().to_owned())
                        .collect(),
                )
            })
            .collect()
    };
    let missing: Vec<String> = ["dead-code:missing", "items:missing", "env-reads:missing"]
        .map(str::to_owned)
        .into();
    let partial: Vec<String> = ["dead-code:partial", "items:missing", "env-reads:missing"]
        .map(str::to_owned)
        .into();
    let cold = read();
    assert_eq!(
        summary(&cold),
        [
            ("app".to_owned(), false, missing.clone(), vec![]),
            ("other".to_owned(), false, missing.clone(), vec![]),
            ("util".to_owned(), false, missing.clone(), vec![]),
        ]
    );
    assert_eq!(scratch.outputs(), Vec::<PathBuf>::new());
    let built = scratch.sr(&["build", "--release"]);
    assert_eq!(built.status.code(), Some(0));
    let known = read();
    assert_eq!(
        summary(&known),
        [
            ("app".to_owned(), true, partial.clone(), vec![]),
            ("other".to_owned(), true, partial.clone(), vec![]),
            ("util".to_owned(), true, partial.clone(), vec!["dead_code".to_owned()]),
        ]
    );
    let kinds = vec!["dead-code", "items", "env-reads"];
    for record in &known {
        assert_eq!(record.get("producer").get("compiler").text(), "rustc");
        assert_eq!(record.get("producer").get("backend").text(), "toolchain-default");
        assert_eq!(record.get("missing").get("reason"), &Json::Null);
        assert_eq!(record.get("missing").get("kinds").texts(), kinds);
    }
    let outputs = scratch.outputs();
    assert_eq!(read(), known, "warm evidence changes");
    assert_eq!(scratch.outputs(), outputs);
    scratch.write("app/src/main.rs", "fn main() { missing(); }\n");
    let changed = read();
    assert_eq!(
        summary(&changed),
        [
            ("app".to_owned(), false, missing.clone(), vec![]),
            ("other".to_owned(), true, partial.clone(), vec![]),
            ("util".to_owned(), true, partial.clone(), vec!["dead_code".to_owned()]),
        ]
    );
    let failed = scratch.sr(&["build", "--release"]);
    assert_eq!(failed.status.code(), Some(1));
    assert_eq!(read(), changed, "unrelated failure loses evidence");
    scratch.write("app/src/main.rs", app);
    assert_eq!(read(), known, "restored input loses its valid record");
    scratch.write("util/src/data.txt", "changed macro input");
    let changed = read();
    assert_eq!(
        summary(&changed),
        [
            ("app".to_owned(), false, missing.clone(), vec![]),
            ("other".to_owned(), true, partial, vec![]),
            ("util".to_owned(), false, missing, vec![]),
        ]
    );
    assert_eq!(changed[0].get("missing").get("reason").text(), "dependency");
    assert_eq!(
        changed[0].get("missing").get("producers").items(),
        &[Json::Object(vec![
            ("unit".to_owned(), Json::Text(known[2].get("unit").text().to_owned())),
            ("run".to_owned(), Json::Bool(false)),
        ])]
    );
    scratch.write("util/src/data.txt", "hi");
    assert_eq!(read(), known);
    let context = scratch.sr(&[
        "query",
        "evidence",
        "--mode",
        "build",
        "--format",
        "json",
        "--fact",
        "dead-code",
    ]);
    assert_eq!(context.status.code(), Some(0));
    let contexts: Vec<_> = String::from_utf8(context.stdout)
        .unwrap()
        .lines()
        .map(Json::parse)
        .collect();
    let units: Vec<_> = known.iter().map(|record| record.get("unit").text()).collect();
    for record in &contexts {
        assert_eq!(record.get("producer"), &Json::Null);
        assert!(
            !units.contains(&record.get("unit").text()),
            "profile context reuses another unit"
        );
    }
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    for flags in [r#"["-Z", "codegen-backend=llvm"]"#, r#"["-Zcodegen-backend=llvm"]"#] {
        scratch.write(
            "subrosa.toml",
            &format!("{root}\n[profile.release]\nrustflags = {flags}\n"),
        );
        let built = scratch.sr(&["build", "--release"]);
        assert_eq!(built.status.code(), Some(0));
        let explicit = read();
        assert_eq!(summary(&explicit), summary(&known));
        for (record, default) in explicit.iter().zip(&known) {
            let producer = record.get("producer");
            assert_eq!(producer.get("backend").text(), "llvm");
            assert_eq!(
                producer.get("backend-identity"),
                default.get("producer").get("backend-identity")
            );
        }
    }
    scratch.write("subrosa.toml", &root);
    assert_eq!(read(), known);
}

/// Contract: a check of a member with the fact collector keeps the items, references and bindings of rustc in its
/// output tree. A read-only evidence query gives them with no compile, and a changed source refuses them. A damaged
/// file gives no fact, and the next check writes it again.
/// Catches a fact at a wrong place or target, a lost call, owner or binding type, a fact that outlives its source, and a
/// fact of a damaged file.
/// Oracle: the byte places below, counted by hand in the two sources, and the definition that each name resolves to
/// under the rules of the language. A head is the signature of its definition, without the body.
#[cfg(feature = "toolchain")]
#[test]
fn evidence_gives_the_items_and_references_of_a_check() {
    let scratch = Scratch::new("facts");
    let app = "fn main() {\n    let point = util::make(1);\n    println!(\"{}\", point.double());\n}\n";
    scratch.write(
        "util/src/lib.rs",
        "pub struct Point {\n    pub x: u8,\n}\n\nimpl Point {\n    pub fn double(&self) -> u8 {\n        self.x * 2\n    }\n}\n\n\
         pub fn make(x: u8) -> Point {\n    Point { x: x + 1 }\n}\n",
    );
    scratch.write("app/src/main.rs", app);
    scratch.collects();
    assert_eq!(scratch.sr(&["check"]).status.code(), Some(0));
    let trace = scratch.0.join("facts.trace.json");
    let args = [
        "query",
        "evidence",
        "--mode",
        "check",
        "--format",
        "json",
        "--fact",
        "items",
        "--fact",
        "references",
    ];
    let read = || {
        let output = scratch.sr(&[&args[..], &["--trace", trace.to_str().unwrap()]].concat());
        assert_eq!(output.status.code(), Some(0));
        let trace = fs::read_to_string(&trace).unwrap();
        for compiler in ["rustc", "rustc.exe", "clippy-driver", "clippy-driver.exe"] {
            let process = format!("\"name\":\"{compiler}\",\"cat\":\"process\"");
            assert!(!trace.contains(&process), "query starts {compiler}");
        }
        let mut records: Vec<Json> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(Json::parse)
            .collect();
        records.sort_by(|a, b| a.get("crate").text().cmp(b.get("crate").text()));
        records
    };
    let range = |place: &Json| match (place.get("start"), place.get("end")) {
        (Json::Number(start), Json::Number(end)) => format!("{start}-{end}"),
        other => panic!("a place has no range: {other:?}"),
    };
    let facts = |record: &Json| -> Vec<String> {
        let mut facts = Vec::new();
        for fact in record.get("facts").items() {
            facts.push(format!("{}: {}", fact.get("kind").text(), fact.get("coverage").text()));
            // The order of the definitions is no promise. Bindings and references come in the order of their places.
            let items = fact
                .get("items")
                .items()
                .iter()
                .filter(|item| item.get("place") != &Json::Null);
            let (mut definitions, bindings): (Vec<_>, Vec<_>) =
                items.partition(|item| item.get("kind").text() != "binding");
            definitions.sort_by_key(|item| match item.get("place").get("start") {
                Json::Number(start) => *start,
                _ => u64::MAX,
            });
            for item in definitions {
                facts.push(format!(
                    "{} {} {} head {}",
                    item.get("kind").text(),
                    item.get("path").text(),
                    range(item.get("place")),
                    range(item.get("head")),
                ));
            }
            for item in bindings {
                facts.push(format!(
                    "binding {}: {}",
                    range(item.get("place")),
                    item.get("type").text()
                ));
            }
            for reference in fact.get("references").items() {
                let target = reference.get("target");
                let mut text = format!("{} -> ", range(reference.get("place")));
                match target.get("kind").text() {
                    "binding" => write!(text, "binding {}", range(target.get("place"))).unwrap(),
                    _ => text.push_str(target.get("path").text()),
                }
                if reference.get("call") == &Json::Bool(true) {
                    write!(text, " called by {}", reference.get("owner").text()).unwrap();
                }
                facts.push(text);
            }
        }
        facts
    };
    let known = read();
    assert_eq!(
        known.iter().map(facts).collect::<Vec<_>>(),
        [
            vec![
                "items: complete",
                "function app::main 3-7 head 0-9",
                "binding 20-25: Point",
                "references: partial",
                "28-32 -> util",
                "34-38 -> util::make called by app::main",
                "62-67 -> binding 20-25",
                "68-74 -> util::Point::double called by app::main",
            ],
            vec![
                "items: complete",
                "struct util::Point 11-16 head 0-16",
                "field util::Point::x 27-28 head 23-32",
                "method util::Point::double 61-67 head 54-80",
                "function util::make 118-122 head 111-138",
                "binding 69-73: &Point",
                "binding 123-124: u8",
                "references: partial",
                "42-47 -> util::Point",
                "91-95 -> binding 69-73",
                "96-97 -> util::Point::x",
                "133-138 -> util::Point",
                "145-150 -> util::Point",
                "153-154 -> util::Point::x",
                "156-157 -> binding 123-124",
            ],
        ]
    );
    // A new size proves the change, also within one tick of the clock of the file system.
    scratch.write("app/src/main.rs", &app.replace("make(1)", "make(10)"));
    let changed = read();
    assert_eq!(changed[0].get("producer"), &Json::Null);
    assert_eq!(facts(&changed[0]), ["items: missing", "references: missing"]);
    assert_eq!(facts(&changed[1]), facts(&known[1]));
    scratch.write("app/src/main.rs", app);
    assert_eq!(read(), known);

    scratch.damage_facts("&Point");
    let damaged = read();
    assert_eq!(damaged[1].get("producer"), &Json::Null);
    assert_eq!(
        damaged[1].get("missing").get("reason").text(),
        "result: the facts file changed after its check wrote it"
    );
    assert_eq!(facts(&damaged[1]), ["items: missing", "references: missing"]);
    assert_eq!(scratch.sr(&["check"]).status.code(), Some(0));
    assert_eq!(read(), known);
}

/// Explicit LLVM uses the compiler component. A warm check starts no compiler.
#[test]
fn a_check_reuses_the_builtin_llvm_backend() {
    let scratch = Scratch::new("explicit-backend");
    scratch.root(&["util", "app"], "");
    scratch.write("util/src/lib.rs", "pub fn value() -> u8 { 7 }\n");
    let manifest = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write(
        "subrosa.toml",
        &format!("{manifest}\n[profile.dev]\nrustflags = [\"-Zcodegen-backend=llvm\"]\n"),
    );
    let trace = scratch.0.join("backend.trace.json");
    let args = ["check", "-p", "util", "--kind", "lib"];
    let first = scratch.sr(&args);
    assert_eq!(first.status.code(), Some(0));
    let second = scratch.sr(&[args.as_slice(), &["--trace", trace.to_str().unwrap()]].concat());
    assert_eq!(second.status.code(), Some(0));
    let events = fs::read_to_string(&trace).unwrap();
    let name = format!("\"name\":\"rustc{}\",\"cat\":\"process\"", std::env::consts::EXE_SUFFIX);
    assert_eq!(events.matches(&name).count(), 0);
}

/// Contract: `sr check --all-contexts --plan` plans each policy context of the selected package. Each
/// host unit keeps its own features apart from the target units.
/// Catches a lost policy feature, a request feature that reaches a dependency, a merged host and target unit, and a
/// plan that runs its actions. Also catches a feature option that the command takes in place of the policy, and a
/// sanitizer that each context drops. Oracle: the literal `each` contexts of `subject`, and the roles and
/// features of each unit by hand.
#[test]
fn all_contexts_plan_each_policy_context_with_separate_host_units() {
    let scratch = Scratch::new("contexts-plan");
    scratch.root(&["subject", "helper"], "");
    scratch.write(
        "helper/subrosa.toml",
        "[package]\nname = \"helper\"\n\n[features]\nextra = []\n",
    );
    scratch.write("helper/src/lib.rs", "pub fn id() -> u8 {\n    1\n}\n");
    scratch.write(
        "subject/subrosa.toml",
        "[package]\nname = \"subject\"\n\n[deps]\nhelper = true\n\n[build-deps]\nhelper = [\"extra\"]\n\n\
         [features]\na = []\n\n[policy]\nfeatures = \"each\"\n",
    );
    scratch.write("subject/build.rs", "fn main() {\n    let _ = helper::id();\n}\n");
    scratch.write("subject/src/lib.rs", "pub fn value() -> u8 {\n    helper::id()\n}\n");
    let output = scratch.sr(&["check", "--all-contexts", "--plan", "-p", "subject", "--format", "json"]);
    assert_eq!(output.status.code(), Some(0));
    let mut contexts: Vec<(String, Vec<String>)> = Vec::new();
    for line in String::from_utf8(output.stdout).unwrap().lines() {
        let record = Json::parse(line);
        match record.get("type").text() {
            "context" => contexts.push((record.get("policy").text().to_owned(), Vec::new())),
            "unit" => {
                let features: Vec<&str> = (record.get("features").items().iter())
                    .map(|feature| feature.get("name").text())
                    .collect();
                let harness = if record.get("test") == &Json::Bool(true) {
                    " test"
                } else {
                    ""
                };
                let unit = format!(
                    "{} {} {}{harness} [{}]",
                    record.get("package").text(),
                    record.get("kind").text(),
                    record.get("role").text(),
                    features.join(",")
                );
                contexts.last_mut().unwrap().1.push(unit);
            }
            _ => {}
        }
    }
    let units = |feature: &str| {
        [
            "helper lib host [extra]".to_owned(),
            format!("subject build host [{feature}]"),
            "helper lib target []".to_owned(),
            format!("subject lib target [{feature}]"),
            format!("subject lib target test [{feature}]"),
        ]
        .into()
    };
    assert_eq!(
        contexts,
        [("none".to_owned(), units("")), ("feature:a".to_owned(), units("a"))]
    );
    let conflict = scratch.sr(&["check", "--all-contexts", "--features", "a"]);
    assert_eq!(conflict.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(conflict.stderr).unwrap(),
        "error[SR0004]: `--features` does not apply to `--all-contexts`\n  \
         = help: the feature policy of each package selects its contexts, and each context takes each crate kind\n"
    );
    let sanitized = scratch.sr(&["check", "--all-contexts", "--sanitize", "address"]);
    assert_eq!(sanitized.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(sanitized.stderr).unwrap(),
        "error[SR0004]: `--sanitize` does not apply to `--all-contexts`\n  \
         = help: each context builds with the toolchain of its own role, so give `--sanitize` to a run of one\n"
    );
}

/// Contract: `sr check --all-contexts` checks each policy context in one session and one store operation.
/// Each context runs the build script. A unit that two contexts share compiles once. A failed context names itself and
/// keeps the results of the others. An unchanged repeat starts no compiler.
/// Catches a later context that cannot link the build facts of the operation (SR5002), a context that compiles a
/// shared unit again, a failure that discards completed contexts, an unnamed failure, a fix that reruns other contexts,
/// and warm compiler work. Oracle: action counts by hand for the literal fixture, and the process spans of the trace.
#[test]
fn all_contexts_check_each_context_once_and_keep_completed_results() {
    let scratch = Scratch::new("contexts-check");
    scratch.root(&["subject", "helper"], "");
    scratch.write("helper/subrosa.toml", "[package]\nname = \"helper\"\n");
    scratch.write("helper/src/lib.rs", "pub fn id() -> u8 {\n    1\n}\n");
    scratch.write(
        "subject/subrosa.toml",
        "[package]\nname = \"subject\"\n\n[deps]\nhelper = true\n\n[features]\na = []\nb = []\n\n\
         [policy]\nfeatures = \"each\"\n",
    );
    scratch.write(
        "subject/src/lib.rs",
        "pub fn value() -> u8 {\n    helper::id()\n}\n\n#[cfg(feature = \"b\")]\nmod b;\n",
    );
    scratch.write("subject/src/b.rs", "compile_error!(\"b is broken\");\n");
    scratch.write("subject/build.rs", "fn main() {}\n");
    let trace = scratch.0.join("check.trace.json");
    let number = |value: &Json| match value {
        Json::Number(number) => *number,
        _ => u64::MAX,
    };
    let check = |code: i32| {
        let args = ["check", "--all-contexts", "-p", "subject", "--format", "json"];
        let output = scratch.sr(&[&args[..], &["--trace", trace.to_str().unwrap()]].concat());
        assert_eq!(output.status.code(), Some(code));
        let mut seen = Vec::new();
        for line in String::from_utf8(output.stdout).unwrap().lines() {
            let record = Json::parse(line);
            match record.get("type").text() {
                "context" => seen.push(record.get("policy").text().to_owned()),
                "build" => seen.push(format!(
                    "{} compiled, {} reused, failed {:?}",
                    number(record.get("compiled")),
                    number(record.get("reused")),
                    record.get("failed").texts()
                )),
                "diagnostic" if record.get("code") != &Json::Null => {
                    seen.push(format!(
                        "{} {:?}",
                        record.get("code").text(),
                        record.get("notes").texts()
                    ));
                }
                _ => {}
            }
        }
        seen
    };
    let built = |compiled: u64, reused: u64, failed: &[&str]| {
        format!("{compiled} compiled, {reused} reused, failed {failed:?}")
    };
    // A failed context counts the reuse that its events show, as each passed context does (`e9471930`).
    let failed = |compiled: u64| {
        vec![
            "feature:b".to_owned(),
            built(compiled, 5 - compiled, &["subject", "subject"]),
            "SR5003 [\"in context `subject: feature:b`\"]".to_owned(),
        ]
    };
    // The actions of a context: `helper`, the compile and the run of the build script, and `subject` with its test
    // harness. Each context takes each crate kind.
    let passed = |policy: &str, compiled: u64| vec![policy.to_owned(), built(compiled, 5 - compiled, &[])];
    assert_eq!(
        check(1),
        [passed("none", 5), passed("feature:a", 4), failed(4)].concat()
    );
    assert_eq!(
        check(1),
        [passed("none", 0), passed("feature:a", 0), failed(2)].concat()
    );
    scratch.write("subject/src/b.rs", "pub const B: u8 = 2;\n");
    assert_eq!(
        check(0),
        [passed("none", 0), passed("feature:a", 0), passed("feature:b", 2)].concat()
    );
    assert_eq!(
        check(0),
        [passed("none", 0), passed("feature:a", 0), passed("feature:b", 0)].concat()
    );
    let trace = fs::read_to_string(&trace).unwrap();
    for compiler in ["rustc", "rustc.exe"] {
        assert!(
            !trace.contains(&format!("\"name\":\"{compiler}\",\"cat\":\"process\"")),
            "an unchanged repeat starts a compiler"
        );
    }
}

/// Contract: each member compile retains its record of unused externs, so `sr query evidence` gives complete
/// `unused-externs` coverage with the exact unused aliases of each unit. The record prints nothing. A failed unit keeps
/// the facts of the others. Each other lint keeps its outcome: `deny(warnings)` does not reach the forced lint, and an
/// unused import under it still fails. A crate whose crate prelude names the owned lint leaves that lint to rustc, as
/// under stable Cargo (owner, 2026-11-04). So `#![expect(unused_crate_dependencies)]` under `deny(warnings)` passes,
/// and the crate keeps no record. Each entry that only such crates leave unknown gives a SR4016 warning that names
/// each crate and its attribute, and the invariant is `unverified`. Catches a dropped record, a record that renders,
/// mixed units, facts lost after an unrelated failure, a forced lint that `warnings` promotes, a lost error of another
/// lint, a lint forced on a crate that names it, a record asked of that crate, a SR4016 error or a SR4017 for its
/// entries, and an invariant that reports `passed`. Oracle: the aliases that each source uses, by hand. rustc reports
/// the others in name order. A forced lint takes no level from `warnings`. Stable Cargo builds and tests a library
/// with the same prelude and an unused alias with exit status 0, by hand. The messages, by hand.
#[test]
fn member_compiles_retain_the_exact_unused_aliases_of_each_unit() {
    let scratch = Scratch::new("unused-externs");
    let pin = pinned::channel();
    let members = ["subject", "used", "tool", "spare", "testing"];
    scratch.write(
        "subrosa.toml",
        &format!("[workspace]\nmembers = {members:?}\n\n[toolchain]\nchannel = \"{pin}\"\n"),
    );
    for name in &members[1..] {
        scratch.write(
            &format!("{name}/subrosa.toml"),
            &format!("[package]\nname = \"{name}\"\n"),
        );
        scratch.write(&format!("{name}/src/lib.rs"), "pub fn id() -> u8 {\n    1\n}\n");
    }
    scratch.write(
        "subject/subrosa.toml",
        "[package]\nname = \"subject\"\n\n[deps]\nused = true\ntool = true\nspare = true\n\n[test-deps]\ntesting = true\n",
    );
    let lib = "pub fn value() -> u8 {\n    used::id()\n}\n";
    scratch.write("subject/src/lib.rs", lib);
    scratch.write(
        "subject/src/main.rs",
        "fn main() {\n    println!(\"{}\", subject::value() + tool::id());\n}\n",
    );
    let test = "#[test]\nfn adds() {\n    assert_eq!(subject::value() + testing::id(), 2);\n}\n";
    scratch.write("subject/tests/main.rs", test);
    let request = ["-p", "subject", "--kind", "lib", "--kind", "bin", "--kind", "test"];
    let check = |code: i32| {
        let output = scratch.sr(&[&["check", "--format", "json"][..], &request].concat());
        assert_eq!(output.status.code(), Some(code));
        let stdout = String::from_utf8(output.stdout).unwrap();
        // A compiler message gives the message of rustc. A coded error gives its code and its message.
        (stdout.lines().map(Json::parse))
            .filter(|record| record.get("type").text() == "diagnostic")
            .map(|record| match record.get("code").text() {
                "" => record.get("message").get("message").text().to_owned(),
                code => format!("{code} {}", record.get("message").text()),
            })
            .collect::<Vec<_>>()
    };
    let facts = || unused_externs(&scratch, &request);
    // In sort order: the library harness, the binary harness, the test crate, the library, and the binary.
    let complete = [
        "spare complete []",
        "subject complete [\"spare\", \"testing\", \"tool\"]",
        "subject complete [\"spare\", \"testing\", \"used\"]",
        "subject complete [\"spare\", \"tool\", \"used\"]",
        "subject complete [\"spare\", \"tool\"]",
        "subject complete [\"spare\", \"used\"]",
        "testing complete []",
        "tool complete []",
        "used complete []",
    ];
    assert_eq!(check(0), Vec::<String>::new());
    assert_eq!(facts(), complete);
    scratch.write(
        "subject/tests/main.rs",
        &test.replace("testing::id()", "testing::missing()"),
    );
    assert_eq!(
        check(1),
        [
            "cannot find function `missing` in crate `testing`",
            "For more information about this error, try `rustc --explain E0425`.",
            "SR5003 build failed · 1 crate had errors (subject)"
        ]
    );
    let mut kept = complete.to_vec();
    kept.remove(3);
    kept.insert(5, "subject missing []");
    assert_eq!(facts(), kept);
    // The forced lint takes no level from `warnings`, and a denied other lint still fails its crate. The library and
    // its harness compile the same source, so each fails.
    scratch.write("subject/tests/main.rs", test);
    scratch.write("subject/src/lib.rs", &format!("#![deny(warnings)]\n\n{lib}"));
    assert_eq!(check(0), Vec::<String>::new());
    let failed = "SR5003 build failed · 2 crates had errors (subject, subject)";
    scratch.write(
        "subject/src/lib.rs",
        &format!("#![deny(warnings)]\n\nuse std::fmt;\n\n{lib}"),
    );
    let error = "unused import: `std::fmt`";
    assert_eq!(check(1), [error, error, failed]);
    // The library names the owned lint, so rustc decides that lint in it and in its harness. Neither keeps a record.
    let attribute = "#![expect(unused_crate_dependencies)]";
    scratch.write(
        "subject/src/lib.rs",
        &format!("#![deny(warnings)]\n{attribute}\n\n{lib}"),
    );
    assert_eq!(check(0), Vec::<String>::new());
    assert_eq!(scratch.sr(&["build", "-p", "subject"]).status.code(), Some(0));
    assert_eq!(
        facts(),
        [
            "spare complete []",
            "subject complete [\"spare\", \"testing\", \"used\"]",
            "subject complete [\"spare\", \"tool\", \"used\"]",
            "subject complete [\"spare\", \"used\"]",
            "subject missing []",
            "subject missing []",
            "testing complete []",
            "tool complete []",
            "used complete []",
        ]
    );
    let consumer = |harness: bool| {
        format!(
            "crate `subject` (lib, harness {harness}) names the lint in `{attribute}`, so it keeps no record of unused \
             externs"
        )
    };
    let notes = [
        consumer(false),
        consumer(true),
        "the entry is `used` in `[deps]`".to_owned(),
        "the entry is `spare` in `[deps]`".to_owned(),
    ];
    assert_eq!(
        unused_findings(&scratch, &[]),
        (
            Some(0),
            vec![[
                "SR4016 warning".to_owned(),
                "a source attribute of `unused_crate_dependencies` leaves dependencies of package `subject` unverified"
                    .to_owned(),
                notes.join("\n"),
                "remove the attribute, then set the level of the lint in `[lints]`".to_owned(),
            ]]
        )
    );
    assert_eq!(
        invariants(&scratch, &[]),
        r#"{"type":"invariant","invariant":"unused-dependencies","package":"subject","level":null,"result":"unverified","unused":[],"feature-only":[],"test-only":[],"fuzz-only":[],"doctests-only":[],"unmet-condition":[],"source-attribute":[{"table":"deps","crate":null,"when":null,"alias":"used"},{"table":"deps","crate":null,"when":null,"alias":"spare"}],"nightly-only":[],"outside-policy":[],"named-in-source":[],"missing":[],"allowed":[],"stale":[]}"#
    );
}

/// Contract: the native record names each direct alias that a member compile does not use, by
/// its alias, in name order. A use counts after expansion and cfg: through a local macro or a proc macro, and under
/// `cfg(test)` only in the harness. A name in a macro that never expands is no use, and neither is a load through
/// another crate. Each table, a crate scope, and the library of the package reach the record, so subrosa lowers no forced,
/// exempt, or pathless dependency alias. The pathless `proc_macro` of a proc macro is no dependency, and rustc leaves
/// it out. A dependency compile keeps no record, so its coverage is missing.
/// Catches a record by crate name, merged versions, a use lost in an expansion or a cfg, a transitive load taken as a
/// use, a table or the package library left out of the record, and coverage claimed with no record.
/// Oracle: the rule of rustc, applied by hand. Name resolution marks an alias as used. The record names each other
/// `--extern` with a path and no `force` or `nounused` option, from the sorted map of externs.
#[test]
fn the_native_record_names_each_unused_alias_of_each_kind() {
    let scratch = Scratch::new("alias-kinds");
    scratch.root(&["subject", "top", "low", "mac"], "");
    scratch.write("low/subrosa.toml", "[package]\nname = \"low\"\n");
    scratch.write("low/src/lib.rs", "pub fn id() -> u8 {\n    1\n}\n");
    scratch.write("top/subrosa.toml", "[package]\nname = \"top\"\n\n[deps]\nlow = true\n");
    scratch.write("top/src/lib.rs", "pub fn id() -> u8 {\n    low::id()\n}\n");
    scratch.write(
        "mac/subrosa.toml",
        "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
    );
    scratch.write(
        "mac/src/lib.rs",
        "use proc_macro::TokenStream;\n\n#[proc_macro]\npub fn one(_: TokenStream) -> TokenStream {\n    \
         \"1\".parse().unwrap()\n}\n",
    );
    for version in [1, 2] {
        scratch.write(
            &format!("vendor/dup{version}/Cargo.toml"),
            &format!("[package]\nname = \"dup\"\nversion = \"{version}.0.0\"\nedition = \"2021\"\n"),
        );
        let source = format!("pub fn id() -> u8 {{\n    {version}\n}}\n");
        scratch.write(&format!("vendor/dup{version}/src/lib.rs"), &source);
    }
    scratch.write(
        "subject/subrosa.toml",
        "[package]\nname = \"subject\"\n\n[deps]\ntop = true\nlow = true\nmac = true\n\
         old = { path = \"../vendor/dup1\", package = \"dup\" }\nnew = { path = \"../vendor/dup2\", package = \"dup\" }\n\n\
         [build-deps]\ntop = true\n\n[crates.subject.deps]\nspare = { package = \"low\" }\n",
    );
    scratch.write("subject/build.rs", "fn main() {}\n");
    scratch.write(
        "subject/src/lib.rs",
        "macro_rules! via {\n    () => {\n        old::id()\n    };\n}\n\npub fn value() -> u8 {\n    \
         via!() + top::id() + mac::one!()\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn second() {\n        \
         assert_eq!(new::id(), 2);\n    }\n}\n",
    );
    scratch.write(
        "subject/tests/main.rs",
        "#[allow(unused_macros)]\nmacro_rules! never {\n    () => {\n        top::id()\n    };\n}\n\n#[test]\n\
         fn adds() {\n    assert_eq!(old::id() + new::id(), 3);\n}\n",
    );
    let request = ["-p", "subject", "--kind", "lib", "--kind", "test"];
    assert_eq!(scratch.sr(&[&["check"][..], &request].concat()).status.code(), Some(0));
    assert_eq!(
        unused_externs(&scratch, &request),
        [
            // The build script: `[build-deps]`.
            "build-script-build complete [\"top\"]",
            // The two versions of `dup`: dependencies, with no record.
            "dup missing []",
            "dup missing []",
            // `low` and `top`, for the target and for the host.
            "low complete []",
            "low complete []",
            // Only the pathless `proc_macro`.
            "mac complete []",
            // The test crate: `top` only in a macro that never expands, and the library of the package.
            "subject complete [\"low\", \"mac\", \"subject\", \"top\"]",
            // The library: `low` only through `top`, `new` only under `cfg(test)`, and `spare` of its crate scope.
            "subject complete [\"low\", \"new\", \"spare\"]",
            // The library harness.
            "subject complete [\"low\", \"spare\"]",
            "top complete []",
            "top complete []",
        ]
    );
}

/// Contract: rustc records unused externs from 1.79 (rust-lang/rust#115717). On an older stable toolchain, subrosa adds
/// no record option, no `-Z` option, and no bootstrap, so each compile succeeds with no record. `sr query evidence`
/// gives missing `unused-externs` coverage, and the required check fails with SR4016, which names the toolchain and
/// each consumer. A crate whose crate prelude names the owned lint keeps no record on that toolchain either, so no
/// SR4016 warning names the attribute. A `[lints]` level of the owned lint sets only that check, so `deny` fails no
/// crate. Catches an option that the old compiler rejects, coverage claimed with no record, a SR4016 that names the
/// attribute in place of the toolchain, and a level that reaches rustc. Oracle: the release of the mode, and the
/// messages by hand.
#[test]
fn a_toolchain_before_1_79_leaves_unused_dependencies_unverified() {
    let (release, sysroot) = old_rustc();
    let scratch = Scratch::new("old-rustc");
    scratch.write(
        "subrosa.toml",
        &format!("[workspace]\nmembers = [\"subject\", \"spare\"]\n\n[toolchain]\nchannel = \"{release}\"\n"),
    );
    scratch.write(
        "spare/subrosa.toml",
        "[package]\nname = \"spare\"\nedition = \"2021\"\n",
    );
    scratch.write("spare/src/lib.rs", "");
    let manifest = "[package]\nname = \"subject\"\nedition = \"2021\"\n\n[deps]\nspare = true\n";
    scratch.write("subject/subrosa.toml", manifest);
    scratch.write("subject/src/lib.rs", "");
    let set = format!("toolchains.{release}={sysroot}");
    let local = ["--set", set.as_str()];
    let consumer = |harness: bool| {
        format!(
            "context `subject: default` needs a record of unused externs from crate `subject` (lib, harness {harness})"
        )
    };
    let notes = [
        format!("toolchain `{release}` keeps no record of unused externs: the record starts at 1.79"),
        consumer(false),
        consumer(true),
    ];
    assert_eq!(
        unused_findings(&scratch, &local),
        (
            Some(1),
            vec![[
                "SR4016 error".to_owned(),
                "unused dependencies of package `subject` are unverified".to_owned(),
                notes.join("\n"),
                "resolve the listed missing work, then repeat the required check".to_owned(),
            ]]
        )
    );
    assert_eq!(
        unused_externs(&scratch, &[&local[..], &["-p", "subject"]].concat()),
        ["spare missing []", "subject missing []"]
    );
    let unverified = [
        "SR4016 error".to_owned(),
        "unused dependencies of package `subject` are unverified".to_owned(),
        notes.join("\n"),
        "resolve the listed missing work, then repeat the required check".to_owned(),
    ];
    scratch.write("subject/src/lib.rs", "#![allow(unused_crate_dependencies)]\n");
    assert_eq!(unused_findings(&scratch, &local), (Some(1), vec![unverified]));
    scratch.write("subject/src/lib.rs", "");
    scratch.write(
        "subject/subrosa.toml",
        &format!("{manifest}\n[lints]\nunused_crate_dependencies = \"deny\"\n"),
    );
    let check = ["check", "--all-contexts", "-p", "subject", "--format", "json"];
    let output = scratch.sr(&[&check[..], &local].concat());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let codes: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
        .map(|record| record.get("code").text().to_owned())
        .collect();
    assert_eq!((output.status.code(), codes), (Some(1), vec!["SR4016".to_owned()]));
}

/// Contract: each traced action runs on a toolchain before rustc 1.88, which cannot compile the tracer: the naked
/// functions of its Linux shims need 1.88. `sr` carries the tracer, so a link and `sr doc` run traced on rustc 1.78.0. A
/// warm `sr doc` starts no process. rustdoc 1.78 writes no dep-info, so only the trace keys its read of a file that a
/// crate includes in its docs. Catches a tracer that the toolchain of the project must compile, which failed each
/// traced action with SR5014, a tracer that does not load into the processes of rustc 1.78.0, and a doc step that keys
/// no read. Oracle: the line, the link, and the text, by hand. The test needs the old compiler of `cargo xtask tools`.
#[test]
fn the_tracer_runs_on_the_old_compiler() {
    let (release, sysroot) = old_rustc();
    let scratch = Scratch::new("old-tracer");
    scratch.write(
        "subrosa.toml",
        &format!("[workspace]\nmembers = [\"util\", \"app\"]\n\n[toolchain]\nchannel = \"{release}\"\n"),
    );
    scratch.write("util/subrosa.toml", "[package]\nname = \"util\"\nedition = \"2021\"\n");
    scratch.write("util/notes.md", "The first notes.\n");
    scratch.write(
        "util/src/lib.rs",
        "#![doc = include_str!(\"../notes.md\")]\n\n/// The line.\npub fn f() -> &'static str {\n    \"one line\"\n}\n",
    );
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\nedition = \"2021\"\n\n[deps]\nutil = true\n",
    );
    scratch.write(
        "app/src/main.rs",
        "//! Prints the line of [`util::f`].\n\nfn main() {\n    println!(\"{}\", util::f());\n}\n",
    );
    let set = format!("toolchains.{release}={sysroot}");
    let trace = scratch.0.with_extension("trace.json");
    // Runs `sr <args>` with the old compiler. Gives the output and the count of the processes that the run started.
    let run = |args: &[&str]| {
        let output = scratch.sr(&[&["--set", &set, "--trace", trace.to_str().unwrap()][..], args].concat());
        let text = fs::read_to_string(&trace).unwrap();
        let spans =
            text.matches("\"cat\":\"process\"").count() - text.matches("\"name\":\"env\",\"cat\":\"process\"").count();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        (output.status.code(), spans, stderr)
    };
    let (built, _, stderr) = run(&["build"]);
    assert_eq!(built, Some(0), "{stderr}");
    let app = scratch
        .0
        .join("target/debug")
        .join(format!("app{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(Command::new(&app).output().unwrap().stdout, b"one line\n");
    let (documented, _, stderr) = run(&["doc"]);
    assert_eq!(documented, Some(0), "{stderr}");
    let page = fs::read_to_string(scratch.0.join("target/doc/app/index.html")).unwrap();
    assert!(page.contains("href=\"../util/fn.f.html\""), "{page}");
    let (warm, spans, stderr) = run(&["doc"]);
    assert_eq!((warm, spans), (Some(0), 0), "{stderr}");
    scratch.write("util/notes.md", "The second notes.\n");
    let (edited, _, stderr) = run(&["doc"]);
    assert_eq!(edited, Some(0), "{stderr}");
    let page = fs::read_to_string(scratch.0.join("target/doc/util/index.html")).unwrap();
    assert!(
        page.contains("The second notes.") && !page.contains("The first notes."),
        "{page}"
    );
}

/// Contract: a fuzz crate is a consumer that no required context compiles. Each `deps` entry of
/// a fuzz crate is `fuzz-only`, and so is an entry that a fuzz crate receives, that a source of the package names, and
/// that no required consumer uses. A source names the library of the entry, as rustc links it. Such an entry gives no
/// SR4016 and no SR4017. An entry of the same package that no source names and no required consumer uses stays SR4017.
/// Catches a required check that fails for the `libfuzzer-sys` of a fuzz crate, as a fuzz manifest declares
/// it, a fix that removes the `[test-deps]` entry of a fuzz crate, a fuzz crate that turns the invariant off for its
/// package, and a source that names the library `md5` of the entry `md-5`. Oracle: the fixture, by hand: the fuzz crate
/// names `probe` and `md5`, and not `helper`, and no crate uses `spare`.
#[test]
fn a_dependency_of_a_fuzz_crate_is_outside_the_invariant() {
    let scratch = Scratch::new("fuzz-invariant");
    let pin = pinned::channel();
    let members = ["subject", "helper", "probe", "spare", "md-5"];
    let root = format!(
        "[workspace]\nmembers = [{}]\n\n[toolchain]\nchannel = \"{pin}\"\n",
        members.map(|member| format!("\"{member}\"")).join(", ")
    );
    scratch.write("subrosa.toml", &root);
    for name in &members[1..] {
        scratch.write(
            &format!("{name}/subrosa.toml"),
            &format!("[package]\nname = \"{name}\"\n"),
        );
        scratch.write(&format!("{name}/src/lib.rs"), "pub fn id() -> u8 {\n    1\n}\n");
    }
    let md5 = "[package]\nname = \"md-5\"\n\n[crates.md5]\nkind = \"lib\"\npath = \"src/lib.rs\"\n";
    scratch.write("md-5/subrosa.toml", md5);
    let manifest = "[package]\nname = \"subject\"\n\n[deps]\nspare = true\nmd-5 = true\n\n[test-deps]\nprobe = true\n\n\
                    [crates.subject]\nkind = \"lib\"\ntest = false\ndoctest = false\n\n\
                    [crates.parse]\nkind = \"fuzz\"\npath = \"fuzz/parse.rs\"\ndeps = { helper = true }\n";
    scratch.write("subject/subrosa.toml", manifest);
    scratch.write("subject/src/lib.rs", "");
    scratch.write(
        "subject/fuzz/parse.rs",
        "fn main() {\n    probe::id();\n    md5::id();\n}\n",
    );
    let output = scratch.sr(&["check", "--all-contexts", "-p", "subject", "--format", "json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let codes: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
        .map(|record| record.get("code").text().to_owned())
        .filter(|code| !code.is_empty())
        .collect();
    assert_eq!((output.status.code(), codes), (Some(1), vec!["SR4017".to_owned()]));
    // The result, the alias of each unused entry, and each `fuzz-only` entry as `<table> <crate> <alias>`.
    let record = Json::parse(&invariants(&scratch, &[]));
    let aliases = |key: &str| -> Vec<String> {
        (record.get(key).items().iter())
            .map(|entry| {
                [
                    entry.get("table").text(),
                    entry.get("crate").text(),
                    entry.get("alias").text(),
                ]
                .join(" ")
            })
            .collect()
    };
    assert_eq!(
        (record.get("result").text(), aliases("unused"), aliases("fuzz-only")),
        (
            "violated",
            vec!["deps  spare".to_owned()],
            owned(&["test-deps  probe", "deps parse helper", "deps  md-5"])
        )
    );
}

/// Contract: on a toolchain that is not nightly, a root crate whose crate prelude holds `#![feature(..)]` is no
/// required context, because no such rustc reads it. `sr check --all-contexts` leaves it out with a SR4022 warning that
/// names the crate and the attribute, and passes. An entry that only such a crate can use gives a SR4016 warning that
/// names the crate, and the invariant stays unverified. On a nightly toolchain the crate is a required context. Catches
/// a failed required check for the `#![feature(test)]` bench of a stable project, a crate left out in silence, an entry
/// of that crate confirmed or failed, and a crate left out on a nightly toolchain. Oracle: rustc 1.78.0 itself, which
/// refuses `#![feature]` with E0554, and the fixture by hand. Only the bench uses `probe`.
#[test]
fn a_crate_for_a_nightly_compiler_is_no_required_context_on_another_toolchain() {
    let (release, sysroot) = old_rustc();
    let scratch = Scratch::new("nightly-bench");
    let root = |channel: &str| {
        let manifest =
            format!("[workspace]\nmembers = [\"subject\", \"probe\"]\n\n[toolchain]\nchannel = \"{channel}\"\n");
        scratch.write("subrosa.toml", &manifest);
    };
    root(release);
    scratch.write(
        "probe/subrosa.toml",
        "[package]\nname = \"probe\"\nedition = \"2021\"\n",
    );
    scratch.write("probe/src/lib.rs", "pub fn id() -> u8 {\n    1\n}\n");
    scratch.write(
        "subject/subrosa.toml",
        "[package]\nname = \"subject\"\nedition = \"2021\"\n\n[test-deps]\nprobe = true\n\n[crates.subject]\nkind = \"lib\"\n\
         test = false\ndoctest = false\n\n[crates.speed]\nkind = \"bench\"\npath = \"benches/speed.rs\"\nharness = true\n",
    );
    scratch.write("subject/src/lib.rs", "");
    scratch.write(
        "subject/benches/speed.rs",
        "#![feature(test)]\nextern crate test;\n\n#[bench]\nfn one(b: &mut test::Bencher) {\n    b.iter(probe::id);\n}\n",
    );
    let set = format!("toolchains.{release}={sysroot}");
    // The exit status, then the code, severity, message, and notes of each diagnostic of subrosa.
    let check = || {
        let command = [
            "check",
            "--all-contexts",
            "-p",
            "subject",
            "--format",
            "json",
            "--set",
            set.as_str(),
        ];
        let output = scratch.sr(&command);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let findings: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .filter(|record| !record.get("code").text().is_empty())
            .map(|record| {
                let notes = record.get("notes").texts().join("; ");
                let (code, severity) = (record.get("code").text(), record.get("severity").text());
                format!("{code} {severity} {} [{notes}]", record.get("message").text())
            })
            .collect();
        (output.status.code(), findings)
    };
    let skipped = format!(
        "SR4022 warning crate `speed` (bench) of package `subject` needs a nightly compiler, so no required context \
         checks it [its crate prelude holds `#![feature(test)]`, and rustc {release} is not a nightly compiler]"
    );
    let unverified = "SR4016 warning crates that need a nightly compiler leave dependencies of package `subject` \
                      unverified [crate `speed` (bench, harness true) needs a nightly compiler for `#![feature(test)]`, \
                      so no required context compiles it; the entry is `probe` in `[test-deps]`]";
    assert_eq!(check(), (Some(0), vec![skipped, unverified.to_owned()]));
    let record = r#"{"type":"invariant","invariant":"unused-dependencies","package":"subject","level":null,"result":"unverified","unused":[],"feature-only":[],"test-only":[],"fuzz-only":[],"doctests-only":[],"unmet-condition":[],"source-attribute":[],"nightly-only":[{"table":"test-deps","crate":null,"when":null,"alias":"probe"}],"outside-policy":[],"named-in-source":[],"missing":[],"allowed":[],"stale":[]}"#;
    assert_eq!(invariants(&scratch, &["--set", set.as_str()]), record);
    root(pinned::channel());
    assert_eq!(check(), (Some(0), Vec::new()));
}

/// Contract: `sr check --all-contexts` checks the unused dependencies of each first-party package across
/// each crate kind and policy context, from retained facts. `sr query invariants` gives the same answer and compiles
/// nothing. A use in one crate or context keeps an entry, and so does an entry that only enables a feature of a package
/// that another edge reaches. An unused entry is SR4017, an error by default, with a fix: remove it, or move a `[deps]`
/// entry to `[test-deps]` while doctests run. A `[build-deps]` entry serves the build script alone, which no doctest
/// is, so its fix removes it also while doctests run. A `[test-deps]` entry that only doctests can use gives a warning
/// (SR4016), and the query keeps the invariant unverified.
/// The `[lints]` level `warn` makes each finding a warning. A repeat starts no compiler.
/// Catches a finding for a binary-only, test-only, context-only, or feature-only entry, a lost unused entry, a removal
/// that a doctest can contradict, a move of a build dependency to `[test-deps]`, a failure for doctests alone, a
/// doctest-only entry that the query reports as passed, a level that does not apply, and compiler work in a warm check
/// or in the query.
/// Only `testing` can move to test dependencies. A stale production record must suppress that advice.
/// Oracle: the fixture by hand. `spare` reaches each crate of `subject` in both contexts. `probe` reaches each test
/// crate. No source uses either, and the build script of `subject` uses no `[build-deps]` entry.
#[test]
fn a_required_check_finds_unused_dependencies_across_crates_and_contexts() {
    let scratch = Scratch::new("invariants");
    let pin = pinned::channel();
    let members = ["subject", "used", "tool", "spare", "testing", "probe", "shared", "ctx"];
    scratch.write(
        "subrosa.toml",
        &format!("[workspace]\nmembers = {members:?}\n\n[toolchain]\nchannel = \"{pin}\"\n"),
    );
    for name in &members[2..] {
        scratch.write(
            &format!("{name}/subrosa.toml"),
            &format!("[package]\nname = \"{name}\"\n"),
        );
        scratch.write(&format!("{name}/src/lib.rs"), "pub fn id() -> u8 {\n    1\n}\n");
    }
    scratch.write(
        "shared/subrosa.toml",
        "[package]\nname = \"shared\"\n\n[features]\nfast = []\n",
    );
    scratch.write(
        "used/subrosa.toml",
        "[package]\nname = \"used\"\n\n[deps]\nshared = true\n",
    );
    scratch.write("used/src/lib.rs", "pub fn id() -> u8 {\n    shared::id()\n}\n");
    let manifest = "[package]\nname = \"subject\"\n\n[deps]\nused = true\ntool = true\nspare = true\nctx = true\n\
                    shared = [\"fast\"]\ntesting = true\n\n[test-deps]\nprobe = true\n\n[features]\nextra = []\n\n\
                    [policy]\nfeatures = \"each\"\n";
    let doctests = "\n[crates.subject]\nkind = \"lib\"\ndoctest = false\n";
    scratch.write("subject/subrosa.toml", &format!("{manifest}{doctests}"));
    scratch.write(
        "subject/src/lib.rs",
        "pub fn value() -> u8 {\n    used::id()\n}\n\n#[cfg(feature = \"extra\")]\npub fn extra() -> u8 {\n    \
         ctx::id()\n}\n",
    );
    scratch.write(
        "subject/src/main.rs",
        "fn main() {\n    println!(\"{}\", subject::value() + tool::id());\n}\n",
    );
    scratch.write(
        "subject/tests/main.rs",
        "#[test]\nfn adds() {\n    assert_eq!(subject::value() + testing::id() + ctx::id() + tool::id(), 4);\n}\n",
    );
    let trace = scratch.0.join("invariants.trace.json");
    let compilers = || {
        let trace = fs::read_to_string(&trace).unwrap();
        (["rustc", "rustc.exe"].into_iter())
            .filter(|name| trace.contains(&format!("\"name\":\"{name}\",\"cat\":\"process\"")))
            .count()
    };
    let traced = |args: &[&str]| {
        let output = scratch.sr(&[args, &["--format", "json", "--trace", trace.to_str().unwrap()]].concat());
        let stdout = String::from_utf8(output.stdout).unwrap();
        (
            output.status.code(),
            stdout.lines().map(Json::parse).collect::<Vec<_>>(),
        )
    };
    // The exit status, then the code, the severity, the message, the first note, the other notes in sort order, and the
    // help of each finding.
    let check = || {
        let (code, records) = traced(&["check", "--all-contexts", "-p", "subject"]);
        let findings: Vec<[String; 6]> = (records.iter())
            .filter(|record| matches!(record.get("code").text(), "SR4016" | "SR4017"))
            .map(|record| {
                let mut notes = record.get("notes").texts();
                let first = notes.remove(0).to_owned();
                notes.sort_unstable();
                let line = |key: &str| record.get(key).text().to_owned();
                let help = record.get("help").texts().join("\n");
                [
                    line("code"),
                    line("severity"),
                    line("message"),
                    first,
                    notes.join("\n"),
                    help,
                ]
            })
            .collect();
        (code, findings)
    };
    let query = || {
        let (code, records) = traced(&["query", "invariants", "-p", "subject"]);
        assert_eq!(code, Some(0));
        let record = &records[0];
        let entries = |key: &str| -> Vec<String> {
            (record.get(key).items().iter())
                .map(|entry| {
                    format!(
                        "{} {} {}",
                        entry.get("table").text(),
                        entry.get("alias").text(),
                        entry.get("fix").text()
                    )
                })
                .collect()
        };
        // Only the integration test needs `testing`. The binary needs `tool`, and the extra feature needs `ctx`.
        assert_eq!(entries("test-only"), ["deps testing "]);
        let result = record.get("result").text().to_owned();
        (
            result,
            entries("unused"),
            entries("feature-only"),
            entries("doctests-only"),
        )
    };
    let causes = |alias: &str, consumers: &[(&str, bool)]| {
        let mut causes = Vec::new();
        for context in ["subject: none", "subject: feature:extra"] {
            for (kind, harness) in consumers {
                causes.push(format!(
                    "crate `subject` ({kind}, harness {harness}) confirms unused alias `{alias}` in context `{context}`"
                ));
            }
        }
        causes.sort_unstable();
        causes.join("\n")
    };
    let tests = [("lib", true), ("bin", true), ("test", true)];
    let crates = [&[("lib", false), ("bin", false)][..], &tests[..]].concat();
    let remove = "review the declaration, then run `sr fix` to remove it, or rescope it if it has an intended use";
    let unused = |(alias, table): (&str, &str), severity: &str, help: &str| {
        let consumers: &[(&str, bool)] = if table == "deps" { &crates } else { &tests };
        [
            "SR4017".to_owned(),
            severity.to_owned(),
            format!("dependency `{alias}` of package `subject` is unused in every required context"),
            format!("the entry is `{alias}` in `[{table}]`"),
            causes(alias, consumers),
            help.to_owned(),
        ]
    };
    let spare = ("spare", "deps");
    let probe = ("probe", "test-deps");
    assert_eq!(
        check(),
        (
            Some(1),
            vec![unused(spare, "error", remove), unused(probe, "error", remove)]
        )
    );
    let violated = |fix: &str| {
        (
            "violated".to_owned(),
            vec![format!("deps spare {fix}"), format!("test-deps probe {fix}")],
            vec!["deps shared ".to_owned()],
            Vec::new(),
        )
    };
    assert_eq!(query(), violated("remove"));
    assert_eq!(compilers(), 0, "the query starts a compiler");
    assert_eq!(
        check(),
        (
            Some(1),
            vec![unused(spare, "error", remove), unused(probe, "error", remove)]
        )
    );
    assert_eq!(compilers(), 0, "an unchanged check starts a compiler");
    scratch.write(
        "subject/subrosa.toml",
        &format!("{manifest}\n[build-deps]\nprobe = true\n"),
    );
    scratch.write("subject/build.rs", "fn main() {}\n");
    let moved = "run `sr fix` to move the entry to `[test-deps]`, where the doctests of `subject` can still use it. \
                 Remove it when no doctest uses it";
    let doctests_only = [
        "SR4016".to_owned(),
        "warning".to_owned(),
        "the doctests of package `subject` leave test dependencies unverified".to_owned(),
        format!("toolchain `{pin}` keeps no record of the dependencies that doctests use"),
        "the entry is `probe` in `[test-deps]`".to_owned(),
        "keep each entry while a doctest can use it, or set `doctest = false`".to_owned(),
    ];
    let build = |context: &str| {
        format!(
            "crate `build-script-build` (build, harness false) confirms unused alias `probe` in context `{context}`"
        )
    };
    let built = [
        "SR4017".to_owned(),
        "error".to_owned(),
        "dependency `probe` of package `subject` is unused in every required context".to_owned(),
        "the entry is `probe` in `[build-deps]`".to_owned(),
        [build("subject: feature:extra"), build("subject: none")].join("\n"),
        remove.to_owned(),
    ];
    assert_eq!(
        check(),
        (
            Some(1),
            vec![unused(spare, "error", moved), built, doctests_only.clone()]
        )
    );
    fs::remove_file(scratch.0.join("subject/build.rs")).unwrap();
    scratch.write("subject/subrosa.toml", &manifest.replace("spare = true\n", ""));
    assert_eq!(check(), (Some(0), vec![doctests_only]));
    let unknown = (
        "unverified".to_owned(),
        Vec::new(),
        vec!["deps shared ".to_owned()],
        vec!["test-deps probe ".to_owned()],
    );
    assert_eq!(query(), unknown);
    let warned = format!("{manifest}{doctests}\n[lints]\nunused_crate_dependencies = \"warn\"\n");
    scratch.write("subject/subrosa.toml", &warned);
    assert_eq!(
        check(),
        (
            Some(0),
            vec![unused(spare, "warning", remove), unused(probe, "warning", remove)]
        )
    );
    let clean = manifest.replace("spare = true\n", "").replace("probe = true\n", "");
    scratch.write("subject/subrosa.toml", &format!("{clean}{doctests}"));
    assert_eq!(check(), (Some(0), Vec::new()));
    let passed = (
        "passed".to_owned(),
        Vec::new(),
        vec!["deps shared ".to_owned()],
        Vec::new(),
    );
    assert_eq!(query(), passed);
    // The retained test still uses `testing`. The new production source has no current compiler record.
    scratch.write("subject/src/main.rs", "fn main() { testing::id(); }\n");
    let (_, records) = traced(&["query", "invariants", "-p", "subject"]);
    assert_eq!(records[0].get("test-only"), &Json::Array(Vec::new()));
    assert_eq!(compilers(), 0);
}

/// Contract: an entry of `[policy.allow] unused-dependencies` keeps each dependency entry of its package that it names,
/// also one with no use, so `sr check --all-contexts` passes and `sr query invariants` lists the entry with the reason.
/// An allowance is no input of the lock. An alias that keeps nothing is stale: each entry of it has a use, or the
/// package has none. One SR4025 names each stale alias of a package. It is an error, and a warning at the `[lints]`
/// level `warn` of the owned lint, or for a `reason` that starts with `imported`, as `sr import` writes it. An
/// allowance of a package that the project does not have is stale too: a check of each member names it, and a check
/// of one package does not. An alias whose use no source of the package writes stays kept: code that a macro generates
/// uses it, and another target can need it. Catches an allowance that does not keep an unused entry, a stale allowance
/// that passes in silence, also one of a package that the project lost, an allowance that changes the lock, a level
/// that does not apply to SR4025, an imported allowance that fails a migrated project, and a stale alias that another
/// target can need. Oracle: the fixture by hand. The library of `subject` uses `used`, and no crate uses `spare`.
/// `subject` declares no `ghost`, and the project has no package `gone`. The macro `call` of `macros` writes the path
/// `::helper::id`, so only the expansion in `subject` names `helper`.
#[test]
fn an_allowance_keeps_an_unused_entry_and_a_stale_alias_fails() {
    let scratch = Scratch::new("allowance");
    let root = manifest(&["subject", "used", "spare", "helper", "macros"], "");
    scratch.write("subrosa.toml", &root);
    for name in ["used", "spare", "helper", "macros"] {
        scratch.write(
            &format!("{name}/subrosa.toml"),
            &format!("[package]\nname = \"{name}\"\n"),
        );
        scratch.write(&format!("{name}/src/lib.rs"), "pub fn id() -> u8 {\n    1\n}\n");
    }
    scratch.write(
        "macros/src/lib.rs",
        "#[macro_export]\nmacro_rules! call {\n    () => {\n        ::helper::id()\n    };\n}\n",
    );
    let subject = "[package]\nname = \"subject\"\n\n[deps]\nused = true\nspare = true\nhelper = true\nmacros = true\n\n\
                   [crates.subject]\nkind = \"lib\"\ndoctest = false\n";
    scratch.write("subject/subrosa.toml", subject);
    let source = "pub fn id() -> u8 {\n    used::id() + macros::call!()\n}\n";
    scratch.write("subject/src/lib.rs", source);
    // The exit status, then the code, the severity, and the message of each finding of the invariant, with the notes of
    // SR4025.
    let check_in = |selection: &[&str]| {
        let mut args = vec!["check", "--all-contexts", "--format", "json"];
        args.extend(selection);
        let output = scratch.sr(&args);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let findings: Vec<String> = (stdout.lines().map(Json::parse))
            .filter(|record| record.get("code").text().starts_with("SR40"))
            .map(|record| {
                let line = |key: &str| record.get(key).text().to_owned();
                let mut finding = format!("{} {} {}", line("code"), line("severity"), line("message"));
                if line("code") == "SR4025" {
                    write!(finding, " [{}]", record.get("notes").texts().join("; ")).unwrap();
                }
                finding
            })
            .collect();
        (output.status.code(), findings)
    };
    let check = || check_in(&["-p", "subject"]);
    let unused = "SR4017 error dependency `spare` of package `subject` is unused in every required context";
    assert_eq!(check(), (Some(1), vec![unused.to_owned()]));
    let allow = |aliases: &str, reason: &str| {
        let entry = format!(
            "\n[[policy.allow.unused-dependencies]]\npackage = \"subject\"\naliases = [{aliases}]\nreason = \"{reason}\"\n"
        );
        scratch.write("subrosa.toml", &format!("{root}{entry}"));
    };
    let reason = "cargo-machete ignore list (subject/Cargo.toml)";
    allow("\"spare\"", reason);
    assert_eq!(check(), (Some(0), Vec::new()));
    let kept = r#"{"type":"invariant","invariant":"unused-dependencies","package":"subject","level":null,"result":"passed","unused":[],"feature-only":[],"test-only":[],"fuzz-only":[],"doctests-only":[],"unmet-condition":[],"source-attribute":[],"nightly-only":[],"outside-policy":[],"named-in-source":[],"missing":[],"allowed":[{"table":"deps","crate":null,"when":null,"alias":"spare","reason":"cargo-machete ignore list (subject/Cargo.toml)"}],"stale":[]}"#;
    assert_eq!(invariants(&scratch, &[]), kept);
    allow("\"spare\", \"used\", \"ghost\"", reason);
    let stale = |severity: &str, imported: &str| {
        vec![format!(
            "SR4025 {severity} the allowance of package `subject` in `[policy.allow] unused-dependencies` keeps aliases \
             that it does not need [{imported}a required context uses each entry `used`; the package has no entry \
             `ghost` on another package]"
        )]
    };
    assert_eq!(check(), (Some(1), stale("error", "")));
    let violated = kept
        .replace("passed", "violated")
        .replace(r#""stale":[]"#, r#""stale":["used","ghost"]"#);
    assert_eq!(invariants(&scratch, &[]), violated);
    let warned = format!("{subject}\n[lints]\nunused_crate_dependencies = \"warn\"\n");
    scratch.write("subject/subrosa.toml", &warned);
    assert_eq!(check(), (Some(0), stale("warning", "")));
    scratch.write("subject/subrosa.toml", subject);
    allow("\"spare\", \"used\", \"ghost\"", &format!("imported: {reason}"));
    let imported = "its reason starts with `imported`, as `sr import` writes it, so it fails no check; ";
    assert_eq!(check(), (Some(0), stale("warning", imported)));
    let gone = "\n[[policy.allow.unused-dependencies]]\npackage = \"gone\"\naliases = [\"spare\"]\nreason = \"kept\"\n";
    scratch.write("subrosa.toml", &format!("{root}{gone}"));
    assert_eq!(check(), (Some(1), vec![unused.to_owned()]));
    let lost = "SR4025 error the allowance of package `gone` in `[policy.allow] unused-dependencies` keeps aliases that \
                it does not need [the project has no package `gone`, so `spare` keeps no entry]";
    assert_eq!(check_in(&[]), (Some(1), vec![unused.to_owned(), lost.to_owned()]));
    allow("\"spare\", \"helper\"", "kept");
    assert_eq!(check(), (Some(0), Vec::new()));
    scratch.write("subject/src/lib.rs", &format!("use helper as _;\n\n{source}"));
    let named = "SR4025 error the allowance of package `subject` in `[policy.allow] unused-dependencies` keeps aliases \
                 that it does not need [a required context uses each entry `helper`]";
    assert_eq!(check(), (Some(1), vec![named.to_owned()]));
}

/// Contract: the rows of cfgs and visibility read the retained `unexpected_cfgs` and `unreachable_pub` diagnostics of
/// the crates of each package in its required contexts. `sr check --all-contexts` names each distinct finding once for
/// the package: SR4023, a warning at the default level of rustc, and SR4024 only while `[lints]` sets
/// `unreachable_pub`, with the fix of rustc. `sr query invariants` gives each row its own record. A source attribute
/// can allow either lint, so a row with no finding stays unverified, never passed. Catches a finding that each crate
/// or context repeats, a lost finding, a visibility row that subrosa forces with no `[lints]` key, and a row that
/// passes on partial coverage. Oracle: the fixture by hand. The library of `subject` tests `cfg(loom)` at line 7,
/// column 7, and declares no `[cfg]`. Its private module holds a `pub fn` at line 2, column 5, which no other crate
/// can reach, so rustc suggests `pub(crate)`. A place names its file as rustc does, with the separator of the host.
#[test]
fn the_rows_of_cfgs_and_visibility_name_each_retained_finding_once() {
    let scratch = Scratch::new("rows");
    scratch.root(&["subject"], "");
    let manifest = "[package]\nname = \"subject\"\n\n[features]\nextra = []\n\n[policy]\nfeatures = \"each\"\n";
    scratch.write("subject/subrosa.toml", manifest);
    let source = "mod inner {\n    pub fn value() -> u8 {\n        1\n    }\n}\n\n#[cfg(loom)]\npub fn loom() {}\n\n\
                  pub fn value() -> u8 {\n    inner::value()\n}\n";
    scratch.write("subject/src/lib.rs", source);
    // The code, the severity, the message, the notes, and the help of each finding of the rows.
    let check = || {
        let output = scratch.sr(&["check", "--all-contexts", "-p", "subject", "--format", "json"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let findings: Vec<String> = (stdout.lines().map(Json::parse))
            .filter(|record| matches!(record.get("code").text(), "SR4023" | "SR4024"))
            .map(|record| {
                let line = |key: &str| record.get(key).text().to_owned();
                let notes = record.get("notes").texts().join("; ");
                let help = record.get("help").texts().join("; ");
                format!(
                    "{} {} {} [{notes}] {help}",
                    line("code"),
                    line("severity"),
                    line("message")
                )
            })
            .collect();
        (output.status.code(), findings)
    };
    let rows = || {
        let output = scratch.sr(&["query", "invariants", "-p", "subject", "--format", "json"]);
        assert_eq!(output.status.code(), Some(0));
        let stdout = String::from_utf8(output.stdout).unwrap();
        let rows = records(&stdout, "invariant").into_iter();
        let rows = rows.filter(|record| {
            ["undeclared-cfgs", "unreachable-pub"]
                .iter()
                .any(|row| record.contains(&format!(r#""invariant":"{row}","#)))
        });
        rows.map(str::to_owned).collect::<Vec<_>>()
    };
    // Each text below holds `/` only in its place. A record escapes a `\`.
    let native = |finding: &str| finding.replace('/', std::path::MAIN_SEPARATOR_STR);
    let escaped = |row: &str| row.replace('/', &std::path::MAIN_SEPARATOR.escape_default().to_string());
    let cfgs = native(
        "SR4023 warning conditions of package `subject` name cfgs that it does not declare [`subject/src/lib.rs:7:7`: \
         unexpected `cfg` condition name: `loom`] declare each name in the `[cfg]` of the package, or remove the \
         condition",
    );
    assert_eq!(check(), (Some(0), vec![cfgs.clone()]));
    let found = escaped(
        r#"{"type":"invariant","invariant":"undeclared-cfgs","package":"subject","level":null,"result":"violated","coverage":"partial","findings":[{"message":"unexpected `cfg` condition name: `loom`","place":"subject/src/lib.rs:7:7","fix":null}],"missing":[]}"#,
    );
    let off = r#"{"type":"invariant","invariant":"unreachable-pub","package":"subject","level":null,"result":"off","coverage":"partial","findings":[],"missing":[]}"#;
    assert_eq!(rows(), [found.as_str(), off]);
    scratch.write(
        "subject/subrosa.toml",
        &format!("{manifest}\n[lints]\nunreachable_pub = \"warn\"\n"),
    );
    let visibility = native(
        "SR4024 warning package `subject` has `pub` items that no other crate can reach [`subject/src/lib.rs:2:5`: \
         unreachable `pub` item. Fix: `pub(crate)`] give each item the visibility that rustc suggests, or remove the \
         item",
    );
    assert_eq!(check(), (Some(0), vec![cfgs, visibility]));
    let narrowed = escaped(
        r#"{"type":"invariant","invariant":"unreachable-pub","package":"subject","level":"warn","result":"violated","coverage":"partial","findings":[{"message":"unreachable `pub` item","place":"subject/src/lib.rs:2:5","fix":"pub(crate)"}],"missing":[]}"#,
    );
    assert_eq!(rows(), [found, narrowed]);
    let declared = format!("{manifest}\n[cfg]\nloom = []\n\n[lints]\nunreachable_pub = \"warn\"\n");
    scratch.write("subject/subrosa.toml", &declared);
    scratch.write("subject/src/lib.rs", &source.replace("    pub fn", "    pub(crate) fn"));
    assert_eq!(check(), (Some(0), Vec::new()));
    let clean = [
        r#"{"type":"invariant","invariant":"undeclared-cfgs","package":"subject","level":null,"result":"unverified","coverage":"partial","findings":[],"missing":[]}"#,
        r#"{"type":"invariant","invariant":"unreachable-pub","package":"subject","level":"warn","result":"unverified","coverage":"partial","findings":[],"missing":[]}"#,
    ];
    assert_eq!(rows(), clean);
}

/// Contract: the row of feature contexts passes only when each unit of a member in each policy context of its package
/// has a producer, and the MSRV row only when each unit of a member in each MSRV context has one, from the results of
/// the exact minimum compiler. `sr query invariants` starts no toolchain: an MSRV context whose toolchain no earlier
/// command found is missing work. An edition that the minimum compiler cannot read violates the MSRV row with SR4021. A
/// package that states no `rust-version` has an `off` MSRV row. Catches a row that passes before its contexts ran, a
/// result of the build compiler that passes the MSRV row, a query that starts a compiler, and a lost SR4021. Oracle:
/// the fixture by hand. `subject` states `rust-version = "1.78"` with edition 2021, and holds a library, so its policy
/// context `default` compiles the library and its test harness, and its MSRV context the library alone. `plain` states
/// no `rust-version`.
#[test]
fn the_rows_of_contexts_pass_only_on_the_results_of_each_context() {
    let (release, sysroot) = old_rustc();
    let scratch = Scratch::new("context-rows");
    scratch.root(&["subject", "plain"], "");
    let subject = "[package]\nname = \"subject\"\nedition = \"2021\"\nrust-version = \"1.78\"\n";
    scratch.write("subject/subrosa.toml", subject);
    scratch.write("subject/src/lib.rs", "pub fn one() -> u8 {\n    1\n}\n");
    scratch.write("plain/subrosa.toml", "[package]\nname = \"plain\"\n");
    scratch.write("plain/src/lib.rs", "pub fn two() -> u8 {\n    2\n}\n");
    let local = format!("toolchains.{release}={sysroot}");
    let trace = scratch.0.join("rows.trace.json");
    let sr = |args: &[&str]| {
        let common = ["--set", local.as_str(), "--trace", trace.to_str().unwrap()];
        scratch.sr(&[args, &common].concat())
    };
    // The package, the invariant, the result, the findings, and the missing work of each row of contexts.
    let rows = || {
        let output = sr(&["query", "invariants", "--format", "json"]);
        assert_eq!(output.status.code(), Some(0));
        let stdout = String::from_utf8(output.stdout).unwrap();
        (records(&stdout, "invariant").into_iter().map(Json::parse))
            .filter(|row| matches!(row.get("invariant").text(), "feature-contexts" | "msrv"))
            .map(|row| {
                let findings: Vec<String> = (row.get("findings").items().iter())
                    .map(|finding| format!("{} ({})", finding.get("message").text(), finding.get("fix").text()))
                    .collect();
                let line = |key: &str| row.get(key).text().to_owned();
                let missing = row.get("missing").texts().join("; ");
                format!(
                    "{} {} {} [{}] [{missing}]",
                    line("package"),
                    line("invariant"),
                    line("result"),
                    findings.join("; ")
                )
            })
            .collect::<Vec<_>>()
    };
    let compilers = || {
        let trace = fs::read_to_string(&trace).unwrap();
        (["rustc", "rustc.exe"].into_iter())
            .filter(|name| trace.contains(&format!("\"name\":\"{name}\",\"cat\":\"process\"")))
            .count()
    };
    let unchecked = |package: &str| {
        format!(
            "{package} feature-contexts unverified [] [context `{package}: default` needs the producer of crate \
             `{package}` (lib, harness false) and of 1 other unit]"
        )
    };
    let installs = "subject msrv unverified [] [context `subject: default (msrv 1.78.0)` needs rustc 1.78.0, which `sr \
                    check --msrv` installs]";
    let off = "plain msrv off [] []";
    assert_eq!(sr(&["lock"]).status.code(), Some(0));
    assert_eq!(
        rows(),
        [
            unchecked("plain"),
            off.to_owned(),
            unchecked("subject"),
            installs.to_owned()
        ]
    );
    assert_eq!(sr(&["check", "--all-contexts"]).status.code(), Some(0));
    let checked = |package: &str| format!("{package} feature-contexts passed [] []");
    assert_eq!(
        rows(),
        [
            checked("plain"),
            off.to_owned(),
            checked("subject"),
            installs.to_owned()
        ]
    );
    assert_eq!(sr(&["check", "--msrv"]).status.code(), Some(0));
    assert_eq!(
        rows(),
        [
            checked("plain"),
            off.to_owned(),
            checked("subject"),
            "subject msrv passed [] []".to_owned()
        ]
    );
    assert_eq!(compilers(), 0, "the query starts a compiler");
    scratch.write("subject/subrosa.toml", &subject.replace("2021", "2024"));
    let refused = "subject msrv violated [edition `2024` of package `subject` needs rustc 1.85, and its `rust-version` \
                   is 1.78 (raise `rust-version` to 1.85, or set an older `edition`)] []";
    assert_eq!(rows()[3], refused);
}

/// One domain has one owner of each native library. Separate domains can choose different owners until one
/// program links both. Catches a lock with two member claims and a link that silently used the second library
/// for both calls. The hand-written graph reaches north through util and south directly.
#[test]
fn native_owners_must_agree_in_a_domain_and_in_a_program() {
    let scratch = Scratch::new("native-owners");
    let members = ["north", "south", "util", "app"];
    for name in ["north", "south"] {
        scratch.write(
            &format!("{name}/subrosa.toml"),
            &format!("[package]\nname = \"{name}\"\nlinks = \"reading\"\n"),
        );
        scratch.write(&format!("{name}/build.rs"), "fn main() {}\n");
        scratch.write(&format!("{name}/src/lib.rs"), "pub fn read() {}\n");
    }
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[deps]\nnorth = true\n",
    );
    scratch.write("util/src/lib.rs", "pub use north::read;\n");
    scratch.root(&members, "\n[domains.private]\nmembers = [\"north\", \"util\"]\n");
    let app = "[package]\nname = \"app\"\n\n[build-deps]\nsouth = true\n\n[deps]\nutil = true\n";
    scratch.write("app/subrosa.toml", app);
    scratch.write("app/build.rs", "fn main() { south::read(); }\n");
    scratch.write("app/src/main.rs", "fn main() { util::read(); }\n");
    let plan = || scratch.sr(&["build", "-p", "app", "--plan"]);
    let separate = plan();
    assert_eq!(separate.status.code(), Some(0));
    scratch.write("app/subrosa.toml", &format!("{app}south = true\n"));
    scratch.write("app/src/main.rs", "fn main() { util::read(); south::read(); }\n");
    let together = plan();
    scratch.root(&members, "");
    let lock = scratch.sr(&["lock"]);
    for (output, scope) in [(together, "`app`"), (lock, "`default`")] {
        let error = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{error}");
        for part in ["error[SR4030]", scope, "`north`", "`south`", "`reading`"] {
            assert!(error.contains(part), "{error}");
        }
    }
}

/// Contract (SR4029): a crate links one package under each dependency name. Two entries of `alpha` that apply on the
/// host, and that no one version satisfies, stop the plan before a compile. The error names both packages, and its
/// note names the target and the requirement and the condition of each entry. Entries with conditions that never hold
/// together take a version each, and the check passes. Catches the E0464 of rustc after the compile of both packages,
/// which was the result under Cargo, and under subrosa until the plan held this rule (2026-12-04). Oracle: the fixture
/// by hand. `alpha 1` and `alpha 2` share no version. `cfg(any(unix, windows))` and `cfg(not(target_os = "none"))`
/// hold on each lane host, and `cfg(unix)` and `cfg(windows)` hold on none together.
///
/// Only a test crate links an entry of `[deps]` and an entry of `[test-deps]` together. So such a pair with no common
/// version takes a version each: the check of the library passes, and `sr test` stops with SR4029. Catches the lock
/// conflict (SR6010) that stopped each command of such a project: 38 crates of crates.io had this shape on
/// 2026-12-07. Oracle: Cargo 1.102 by hand, for `itoa = "1"` beside a dev `itoa = "0.4"`. It locks both versions,
/// `cargo build` passes, and `cargo test` fails with E0464.
#[test]
fn two_entries_that_apply_together_bind_one_package() {
    let scratch = Scratch::new("entry-versions");
    let pin = pinned::channel();
    let manifest = |one: &str, two: &str| {
        format!(
            "[package]\nname = \"app\"\n\n[deps]\nalpha = [{{ version = \"1\", when = \"{one}\" }}, \
             {{ version = \"2\", when = \"{two}\" }}]\n\n[toolchain]\nchannel = \"{pin}\"\n\n\
             [[policy.allow.duplicates]]\npackage = \"alpha\"\nbuckets = [\"1\", \"2\"]\nreason = \"one for each platform\"\n"
        )
    };
    scratch.write("src/lib.rs", "pub fn v() -> u32 {\n    alpha::V\n}\n");
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    let mut index = String::new();
    for (version, digit) in [("1.0.0", '7'), ("2.0.0", '8')] {
        writeln!(
            index,
            "{{\"name\":\"alpha\",\"vers\":\"{version}\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\
             \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}",
            digit.to_string().repeat(64)
        )
        .unwrap();
        let tree = format!("store/src-v1/alpha-{version}-{}", digit.to_string().repeat(32));
        let manifest = format!("[package]\nname = \"alpha\"\nversion = \"{version}\"\nedition = \"2021\"\n");
        scratch.write(&format!("{tree}/Cargo.toml"), &manifest);
        scratch.write(&format!("{tree}/src/lib.rs"), "pub const V: u32 = 1;\n");
    }
    scratch.write("registry/al/ph/alpha", &index);
    let index = format!("index={}", scratch.0.join("registry").display());
    let check = || scratch.sr(&["check", "--set", index.as_str()]);
    scratch.write("subrosa.toml", &manifest("cfg(unix)", "cfg(windows)"));
    let apart = check();
    assert_eq!(
        apart.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&apart.stderr)
    );
    scratch.write(
        "subrosa.toml",
        &manifest("cfg(any(unix, windows))", "cfg(not(target_os = \\\"none\\\"))"),
    );
    let together = check();
    let stderr = String::from_utf8_lossy(&together.stderr);
    let refused = "error[SR4029]: `app` links two packages as `alpha`: `alpha 1.0.0` and `alpha 2.0.0`\n";
    let entries = "`, the entries `^1` where `cfg(any(unix, windows))` and `^2` where `cfg(not(target_os = \"none\"))` \
                   of `alpha` apply together\n  = note: no one version satisfies both requirements\n";
    assert_eq!(together.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(refused) && stderr.contains(entries) && !stderr.contains("E0464"),
        "{stderr}"
    );
    let tested = format!(
        "[package]\nname = \"app\"\n\n[deps]\nalpha = \"1\"\n\n[test-deps]\nalpha = \"2\"\n\n\
         [toolchain]\nchannel = \"{pin}\"\n\n\
         [[policy.allow.duplicates]]\npackage = \"alpha\"\nbuckets = [\"1\", \"2\"]\nreason = \"one for the tests\"\n"
    );
    scratch.write("subrosa.toml", &tested);
    let library = check();
    assert_eq!(
        library.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&library.stderr)
    );
    let tests = scratch.sr(&["test", "--set", index.as_str()]);
    let stderr = String::from_utf8_lossy(&tests.stderr);
    let entries = "`, the entries `^1` and `^2` of `alpha` apply together\n  = note: no one version satisfies both \
                   requirements\n";
    assert_eq!(tests.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(refused) && stderr.contains(entries), "{stderr}");
}

/// Contract (rule 9): an entry binds the newest version of its package, among those that its dependent binds, that it
/// accepts: the version declares each feature that the entry asks. `q` asks `p >=1` with `old`, which only `p 1.0.0`
/// declares, and `p 2` under a condition that no lane host holds. So the lock holds both versions, and `binds` gives
/// the first entry `p 1`, which the plan links. Catches the conflict that the rule gave where Cargo builds, and a plan
/// that links `p 2.0.0` for the entry, which fails to compile `q` (2026-12-04). Oracle: the fixture by hand. Cargo
/// backtracks from a version that lacks a feature of a dependency to an older one.
#[test]
fn an_entry_binds_the_newest_version_that_has_its_features() {
    let scratch = Scratch::new("entry-features");
    let pin = pinned::channel();
    scratch.write(
        "subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\nq = \"1\"\n\n[toolchain]\nchannel = \"{pin}\"\n"),
    );
    scratch.write("src/lib.rs", "pub fn v() -> u32 {\n    q::v()\n}\n");
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    let line = |name: &str, version: &str, digit: char, (deps, features): (&str, &str)| {
        format!(
            "{{\"name\":\"{name}\",\"vers\":\"{version}\",\"deps\":[{deps}],\"cksum\":\"{}\",\"features\":{{{features}}},\
             \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            digit.to_string().repeat(64)
        )
    };
    let edge = |requirement: &str, features: &str, target: &str| {
        format!(
            "{{\"name\":\"p\",\"req\":\"{requirement}\",\"features\":[{features}],\"optional\":false,\
             \"default_features\":true,\"target\":{target},\"kind\":\"normal\"}}"
        )
    };
    let none = "\"cfg(target_os = \\\"none\\\")\"";
    let deps = format!("{},{}", edge(">=1", "\"old\"", "null"), edge("^2", "", none));
    let p = line("p", "1.0.0", '1', ("", "\"old\":[]")) + &line("p", "2.0.0", '2', ("", ""));
    scratch.write("registry/1/p", &p);
    scratch.write("registry/1/q", &line("q", "1.0.0", '3', (&deps, "")));
    let trees = [
        (
            "p",
            "1.0.0",
            '1',
            "[features]\nold = []\n",
            "#[cfg(feature = \"old\")]\npub const V: u32 = 1;\n",
        ),
        ("p", "2.0.0", '2', "", "pub const W: u32 = 2;\n"),
        (
            "q",
            "1.0.0",
            '3',
            "[dependencies]\np = { version = \">=1\", features = [\"old\"] }\n\n\
             [target.'cfg(target_os = \"none\")'.dependencies]\np = \"2\"\n",
            "pub fn v() -> u32 {\n    p::V\n}\n",
        ),
    ];
    for (name, version, digit, table, lib) in trees {
        let tree = format!("store/src-v1/{name}-{version}-{}", digit.to_string().repeat(32));
        let manifest = format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2021\"\n\n{table}");
        scratch.write(&format!("{tree}/Cargo.toml"), &manifest);
        scratch.write(&format!("{tree}/src/lib.rs"), lib);
    }
    let index = format!("index={}", scratch.0.join("registry").display());
    let checked = scratch.sr(&["check", "--set", index.as_str()]);
    assert_eq!(checked.status.code(), Some(0));
    let lock = fs::read_to_string(scratch.0.join("subrosa.lock")).unwrap();
    let record = format!(
        "[package.\"q 1\"]\nversion = \"1.0.0\"\nsha256 = \"{}\"\ndeps = [\n \"p 1\",\n \"p 2\",\n]\nbinds = [\n \
         {{ version = \">=1\", record = \"p 1\" }},\n]\n",
        "3".repeat(64)
    );
    assert!(
        lock.starts_with("version = \"1.1\"\n") && lock.contains(&record),
        "{lock}"
    );
}

/// Contract: the row of duplicate versions of each lock names each package with records in two
/// buckets that no entry of `[policy.allow] duplicates` allows, with the fix of SR6004, and passes when an entry allows
/// them. A query of some packages gives no row of a lock. The row of private dependencies stays unverified while a
/// `[deps]` entry is not `public`, because no toolchain gets `--extern priv:`, and passes when each entry is `public`.
/// Catches a lost duplicate, a duplicate that an entry allows, a row of a lock in a query of one package, and a row of
/// private dependencies that passes with no check.
/// Oracle: the fixture by hand. `subject` requires `alpha 1` and `helper`, and `helper` requires `alpha 2`, so the lock
/// holds both records. The pinned toolchain is nightly.
#[test]
fn the_rows_of_duplicates_and_private_dependencies_read_the_lock_and_the_manifests() {
    let scratch = Scratch::new("lock-rows");
    let root = manifest(&["subject", "helper"], "");
    scratch.write("subrosa.toml", &root);
    let subject = "[package]\nname = \"subject\"\n\n[deps]\nalpha = \"1\"\nhelper = true\n";
    scratch.write("subject/subrosa.toml", subject);
    scratch.write(
        "subject/src/lib.rs",
        "pub fn v() -> u32 {\n    alpha::V + helper::v()\n}\n",
    );
    let helper = "[package]\nname = \"helper\"\n\n[deps]\nalpha = \"2\"\n";
    scratch.write("helper/subrosa.toml", helper);
    scratch.write("helper/src/lib.rs", "pub fn v() -> u32 {\n    alpha::V\n}\n");
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    let mut index = String::new();
    for (version, digit) in [("1.0.0", '7'), ("2.0.0", '8')] {
        writeln!(
            index,
            "{{\"name\":\"alpha\",\"vers\":\"{version}\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\
             \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}",
            digit.to_string().repeat(64)
        )
        .unwrap();
        let tree = format!("store/src-v1/alpha-{version}-{}", digit.to_string().repeat(32));
        let manifest = format!("[package]\nname = \"alpha\"\nversion = \"{version}\"\nedition = \"2021\"\n");
        scratch.write(&format!("{tree}/Cargo.toml"), &manifest);
        scratch.write(&format!("{tree}/src/lib.rs"), "pub const V: u32 = 1;\n");
    }
    scratch.write("registry/al/ph/alpha", &index);
    let index = format!("index={}", scratch.0.join("registry").display());
    let sr = |args: &[&str]| scratch.sr(&[args, &["--set", index.as_str()]].concat());
    let rows = |args: &[&str]| {
        let output = sr(&[&["query", "invariants", "--format", "json"], args].concat());
        assert_eq!(output.status.code(), Some(0));
        let stdout = String::from_utf8(output.stdout).unwrap();
        (records(&stdout, "invariant").into_iter())
            .filter(|row| {
                ["duplicate-versions", "private-dependencies"]
                    .iter()
                    .any(|name| row.contains(name))
            })
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(sr(&["lock"]).status.code(), Some(0));
    let toolchain = Json::parse(&rows(&["-p", "subject"])[0]).get("missing").texts()[0].to_owned();
    assert!(toolchain.starts_with("subrosa gives toolchain `"), "{toolchain}");
    let unverified = |package: &str| {
        format!(
            r#"{{"type":"invariant","invariant":"private-dependencies","package":"{package}","level":null,"result":"unverified","coverage":"missing","findings":[],"missing":["{toolchain}"]}}"#
        )
    };
    let fix = r#"allow it with `{ package = \"alpha\", buckets = [\"1\", \"2\"], reason = \"…\" }` in `[policy.allow] duplicates`, or move each requirement to one bucket"#;
    let duplicated = format!(
        r#"{{"type":"invariant","invariant":"duplicate-versions","package":null,"lock":"subrosa.lock","level":"deny-public","result":"violated","coverage":"complete","findings":[{{"message":"`alpha` has 2 packages in `subrosa.lock`: 1.0.0, 2.0.0","place":null,"fix":"{fix}"}}],"missing":[]}}"#
    );
    assert_eq!(rows(&[]), [unverified("helper"), unverified("subject"), duplicated]);
    assert_eq!(rows(&["-p", "subject"]), [unverified("subject")]);
    let allowed =
        "\n[[policy.allow.duplicates]]\npackage = \"alpha\"\nbuckets = [\"1\", \"2\"]\nreason = \"two majors\"\n";
    scratch.write("subrosa.toml", &format!("{root}{allowed}"));
    scratch.write(
        "subject/subrosa.toml",
        &subject.replace(
            " = \"1\"\nhelper = true",
            " = { version = \"1\", public = true }\nhelper = { public = true }",
        ),
    );
    scratch.write(
        "helper/subrosa.toml",
        &helper.replace("\"2\"", "{ version = \"2\", public = true }"),
    );
    assert_eq!(sr(&["lock"]).status.code(), Some(0));
    let passed = |package: &str| {
        format!(
            r#"{{"type":"invariant","invariant":"private-dependencies","package":"{package}","level":null,"result":"passed","coverage":"complete","findings":[],"missing":[]}}"#
        )
    };
    let allows = r#"{"type":"invariant","invariant":"duplicate-versions","package":null,"lock":"subrosa.lock","level":"deny-public","result":"passed","coverage":"complete","findings":[],"missing":[]}"#;
    assert_eq!(rows(&[]), [passed("helper"), passed("subject"), allows.to_owned()]);
}

/// Contract: `sr check --all-contexts` reports one cause once. A crate that does not compile gives its error of rustc
/// once, also when more than one context compiles it. One SR4016 names each package that the failed compile leaves
/// unverified, because the error of that compile says why. Catches the diagnostics of a crate given again in each
/// context, and one SR4016 for each package that a failed compile reaches. Oracle: the fixture by hand: `base` has one
/// type error, and `one` and `two` each use `base` and declare `helper`, so three contexts compile `base`.
#[test]
fn a_failed_compile_reports_once_across_the_contexts() {
    let scratch = Scratch::new("once");
    scratch.root(&["base", "helper", "one", "two"], "");
    scratch.write("helper/subrosa.toml", "[package]\nname = \"helper\"\n");
    scratch.write("helper/src/lib.rs", "pub fn id() -> u8 {\n    1\n}\n");
    scratch.write("base/subrosa.toml", "[package]\nname = \"base\"\n");
    scratch.write("base/src/lib.rs", "pub fn id() -> u8 {\n    \"1\"\n}\n");
    for name in ["one", "two"] {
        let manifest = format!("[package]\nname = \"{name}\"\n\n[deps]\nbase = true\nhelper = true\n");
        scratch.write(&format!("{name}/subrosa.toml"), &manifest);
        scratch.write(
            &format!("{name}/src/lib.rs"),
            "pub fn id() -> u8 {\n    base::id() + helper::id()\n}\n",
        );
    }
    let output = scratch.sr(&["check", "--all-contexts"]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    let count = |text: &str| stderr.matches(text).count();
    let unverified = "error[SR4016]: unused dependencies of 2 packages are unverified\n  \
                      = note: a compile of a required context of each left no result: `one`, `two`\n";
    assert_eq!(
        (
            output.status.code(),
            count("error[E0308]"),
            count("error[SR4016]"),
            count(unverified)
        ),
        (Some(1), 1, 1, 1),
        "{stderr}"
    );
}

/// Contract: an entry whose condition no required context meets gets a SR4016 warning that names the condition. It
/// fails neither `sr check --all-contexts` nor the required `features` check of `sr ci`. `sr query invariants` lists
/// it, and the invariant stays unverified. When the host meets the condition, the coverage of the contexts decides the
/// entry. An unused entry is SR4017. An entry with no consumer, or with a context that gives no facts, stays unknown:
/// SR4016, an error. An entry with no use whose crate a source names stays unverified, because code that no required
/// context compiles can use it: a SR4016 warning names the line, and the check passes. The role of each crate that an
/// entry serves gives the facts of its condition. A proc macro builds on the host, so a check of a target that meets
/// the condition leaves its entry unmet. Catches a migrated cross-platform workspace that fails on a host that a
/// condition excludes, an unmet entry that the query drops or reports as passed, a warning in place of SR4017 or of
/// missing work when the host meets the condition, SR4017 for an entry that only a module of another target uses, and
/// a proc-macro entry that a check of another target judges on the facts of that target. Oracle: the fixture by hand.
/// No lane host has `target_os = "none"`, and `x86_64-unknown-none` has it. `subject` uses `helper` only in a module
/// under that condition, which no host compile reads, and has no build script.
#[test]
fn an_entry_whose_condition_no_required_context_meets_fails_no_check() {
    let scratch = Scratch::new("unmet");
    scratch.root(&["subject", "helper"], "\n[policy]\nrequired = [\"features\"]\n");
    scratch.write("helper/subrosa.toml", "[package]\nname = \"helper\"\n");
    scratch.write("helper/src/lib.rs", "pub fn id() -> u8 {\n    1\n}\n");
    let (unmet, met) = ("cfg(target_os = \"none\")", "cfg(not(target_os = \"none\"))");
    let entry = |table: &str, when: &str| {
        let when = when.replace('"', "\\\"");
        let manifest = format!("[package]\nname = \"subject\"\n\n[{table}]\nhelper = {{ when = \"{when}\" }}\n");
        scratch.write("subject/subrosa.toml", &manifest);
    };
    entry("deps", unmet);
    scratch.write(
        "subject/src/lib.rs",
        &format!("pub fn id() -> u8 {{\n    1\n}}\n\n#[{unmet}]\nmod none;\n"),
    );
    scratch.write("subject/src/none.rs", "pub fn helper() -> u8 {\n    helper::id()\n}\n");
    let check = || unused_findings(&scratch, &[]);
    let finding = |head: &str, message: &str, notes: &[String], help: &str| {
        [head, message, &notes.join("\n"), help].map(str::to_owned)
    };
    let unverified = |notes: &[String]| {
        let message = "unused dependencies of package `subject` are unverified";
        let help = "resolve the listed missing work, then repeat the required check";
        finding("SR4016 error", message, notes, help)
    };
    let warned = finding(
        "SR4016 warning",
        "the required contexts of package `subject` leave conditional dependencies unverified",
        &[
            "no required context meets the condition of these entries".to_owned(),
            format!("the entry is `helper` in `[deps]`, when `{unmet}`"),
        ],
        "check the contexts of a target that meets each condition, with `sr check --all-contexts --target <target>`. \
         A build script and a proc macro run on the host, so their entries need a host that meets the condition",
    );
    assert_eq!(check(), (Some(0), vec![warned.clone()]));
    let unknown = r#"{"type":"invariant","invariant":"unused-dependencies","package":"subject","level":null,"result":"unverified","unused":[],"feature-only":[],"test-only":[],"fuzz-only":[],"doctests-only":[],"unmet-condition":[{"table":"deps","crate":null,"when":"cfg(target_os = \"none\")","alias":"helper"}],"source-attribute":[],"nightly-only":[],"outside-policy":[],"named-in-source":[],"missing":[],"allowed":[],"stale":[]}"#;
    assert_eq!(invariants(&scratch, &[]), unknown);
    let output = scratch.sr(&["ci", "--format", "json"]);
    let ci = (
        output.status.code(),
        obligations(&String::from_utf8(output.stdout).unwrap()),
    );
    assert_eq!(ci, (Some(0), vec!["features passed".to_owned()]));
    entry("deps", met);
    let named = finding(
        "SR4016 warning",
        "the sources of package `subject` name dependencies that no required context uses",
        &[
            format!("the entry is `helper` in `[deps]`, when `{met}`"),
            "`subject/src/none.rs:2` names `helper`".to_owned(),
        ],
        "check the contexts that compile each named line, for example with `sr check --all-contexts --target \
         <target>`. Remove an entry that no context uses",
    );
    assert_eq!(check(), (Some(0), vec![named]));
    let source = r#"{"type":"invariant","invariant":"unused-dependencies","package":"subject","level":null,"result":"unverified","unused":[],"feature-only":[],"test-only":[],"fuzz-only":[],"doctests-only":[],"unmet-condition":[],"source-attribute":[],"nightly-only":[],"outside-policy":[],"named-in-source":[{"table":"deps","crate":null,"when":"cfg(not(target_os = \"none\"))","alias":"helper","place":"subject/src/none.rs:2"}],"missing":[],"allowed":[],"stale":[]}"#;
    assert_eq!(invariants(&scratch, &[]), source);
    fs::remove_file(scratch.0.join("subject/src/none.rs")).unwrap();
    scratch.write("subject/src/lib.rs", "pub fn id() -> u8 {\n    1\n}\n");
    let mut notes = vec![format!("the entry is `helper` in `[deps]`, when `{met}`")];
    for harness in [false, true] {
        notes.push(format!(
            "crate `subject` (lib, harness {harness}) confirms unused alias `helper` in context `subject: default`"
        ));
    }
    assert_eq!(
        check(),
        (
            Some(1),
            vec![finding(
                "SR4017 error",
                "dependency `helper` of package `subject` is unused in every required context",
                &notes,
                "run `sr fix` to move the entry to `[test-deps]`, where the doctests of `subject` can still use it. \
                 Remove it when no doctest uses it",
            )]
        )
    );
    entry("build-deps", met);
    let received = ["no required crate receives entry `helper`".to_owned()];
    assert_eq!(check(), (Some(1), vec![unverified(&received)]));
    entry("deps", met);
    scratch.write("subject/src/lib.rs", "pub fn id() -> u8 {\n    \"1\"\n}\n");
    // The compile of `subject` fails, and its own error says why. So the SR4016 names no line of a producer.
    let unbuilt = finding(
        "SR4016 error",
        "unused dependencies of package `subject` are unverified",
        &["a compile of a required context left no result".to_owned()],
        "correct each failure of this check, then repeat the required check",
    );
    assert_eq!(check(), (Some(1), vec![unbuilt]));
    entry("deps", unmet);
    let manifest = fs::read_to_string(scratch.0.join("subject/subrosa.toml")).unwrap()
        + "\n[crates.subject]\nkind = \"proc-macro\"\n";
    scratch.write("subject/subrosa.toml", &manifest);
    scratch.write(
        "subject/src/lib.rs",
        "use proc_macro::TokenStream;\n\n#[proc_macro]\npub fn same(input: TokenStream) -> TokenStream {\n    input\n}\n",
    );
    let target = ["--target", "x86_64-unknown-none"];
    assert_eq!(unused_findings(&scratch, &target), (Some(0), vec![warned]));
    assert_eq!(invariants(&scratch, &target), unknown);
}

/// Contract: the doctests of a library or a proc macro receive `[test-deps]`, as in Cargo, also with `test = false`.
/// `doctest` decides whether they run. So a `[test-deps]` entry whose one consumer is the doctests gives the SR4016
/// warning, fails no check, and leaves the invariant unverified. With `doctest = false` too, no crate receives the
/// entry: SR4016, an error. Catches an error for a test dependency of the doctests alone in a crate with `test =
/// false`, and a doctest rule that skips the doctests of a proc macro. Oracle: the fixture by hand, and `cargo test`,
/// which gives the dev-dependencies to the doctests of a crate with `test = false`. Only the doctest of `subject` uses
/// `probe`.
#[test]
fn a_test_dependency_of_the_doctests_alone_warns_also_with_test_false() {
    let scratch = Scratch::new("doctests-alone");
    let pin = pinned::channel();
    scratch.root(&["subject", "probe"], "");
    scratch.write("probe/subrosa.toml", "[package]\nname = \"probe\"\n");
    scratch.write("probe/src/lib.rs", "pub fn id() -> u8 {\n    1\n}\n");
    let manifest = |kind: &str, keys: &str| {
        let manifest = "[package]\nname = \"subject\"\n\n[test-deps]\nprobe = true\n\n[crates.subject]\n";
        scratch.write("subject/subrosa.toml", &format!("{manifest}kind = \"{kind}\"\n{keys}"));
    };
    manifest("lib", "test = false\n");
    scratch.write(
        "subject/src/lib.rs",
        "/// ```\n/// assert_eq!(subject::id(), probe::id());\n/// ```\npub fn id() -> u8 {\n    1\n}\n",
    );
    let warned = [
        "SR4016 warning".to_owned(),
        "the doctests of package `subject` leave test dependencies unverified".to_owned(),
        format!(
            "toolchain `{pin}` keeps no record of the dependencies that doctests use\nthe entry is `probe` in \
             `[test-deps]`"
        ),
        "keep each entry while a doctest can use it, or set `doctest = false`".to_owned(),
    ];
    assert_eq!(unused_findings(&scratch, &[]), (Some(0), vec![warned.clone()]));
    assert_eq!(
        invariants(&scratch, &[]),
        r#"{"type":"invariant","invariant":"unused-dependencies","package":"subject","level":null,"result":"unverified","unused":[],"feature-only":[],"test-only":[],"fuzz-only":[],"doctests-only":[{"table":"test-deps","crate":null,"when":null,"alias":"probe"}],"unmet-condition":[],"source-attribute":[],"nightly-only":[],"outside-policy":[],"named-in-source":[],"missing":[],"allowed":[],"stale":[]}"#
    );
    manifest("lib", "test = false\ndoctest = false\n");
    let unverified = [
        "SR4016 error",
        "unused dependencies of package `subject` are unverified",
        "no required crate receives entry `probe`",
        "resolve the listed missing work, then repeat the required check",
    ]
    .map(str::to_owned);
    assert_eq!(unused_findings(&scratch, &[]), (Some(1), vec![unverified]));
    manifest("proc-macro", "test = false\n");
    scratch.write(
        "subject/src/lib.rs",
        "use proc_macro::TokenStream;\n\n/// ```\n/// assert_eq!(probe::id(), 1);\n/// ```\n#[proc_macro]\npub fn \
         same(input: TokenStream) -> TokenStream {\n    input\n}\n",
    );
    assert_eq!(unused_findings(&scratch, &[]), (Some(0), vec![warned]));
}

/// Contract: each feature policy derives its linear contexts. `none` and a list take no
/// default features. A set in a list is one context with each feature of the set. `each` takes none, then the defaults, then each other feature alone. `all` takes each feature.
/// A context of `test-features` is a declared context too, after those of `features`.
/// A publishable package also gets each context isolated, first. A private package gets none isolated. Packages come in
/// the order of their directories.
/// Catches a lost or extra context, a wrong default, a power set, and isolation of a private package.
/// Oracle: the rules above, applied by hand to the fixture.
#[test]
fn each_feature_policy_derives_its_linear_contexts() {
    let scratch = Scratch::new("policies");
    let members = ["n", "d", "e", "al", "l", "p", "s", "t"];
    scratch.write("subrosa.toml", &format!("[workspace]\nmembers = {members:?}\n"));
    let features = "[features]\ndefault = [\"a\"]\na = []\nb = []\n";
    for (name, rest) in [
        ("n", "\n[policy]\nfeatures = \"none\"\n"),
        ("d", ""),
        ("e", "\n[policy]\nfeatures = \"each\"\n"),
        ("al", "\n[policy]\nfeatures = \"all\"\n"),
        ("l", "\n[policy]\nfeatures = [\"b\"]\n"),
        ("p", "\n[policy]\nfeatures = \"default\"\n"),
        ("s", "\n[policy]\nfeatures = [\"mode:none\", [\"b\", \"a\"]]\n"),
        (
            "t",
            "\n[policy]\nfeatures = \"none\"\ntest-features = [\"mode:none\", \"b\"]\n",
        ),
    ] {
        let package = match name {
            "p" => "[package]\nname = \"p\"\nversion = \"0.1.0\"\nlicense = \"MIT\"\ndescription = \"A package\"\n\
                    publish = [\"crates-io\"]\n"
                .to_owned(),
            _ => format!("[package]\nname = \"{name}\"\n"),
        };
        scratch.write(&format!("{name}/subrosa.toml"), &format!("{package}\n{features}{rest}"));
        scratch.write(&format!("{name}/src/lib.rs"), "");
    }
    let output = scratch.sr(&["query", "--view", "contexts", "--format", "json"]);
    assert_eq!(output.status.code(), Some(0));
    let contexts: Vec<String> = (String::from_utf8(output.stdout).unwrap().lines().map(Json::parse))
        .map(|record| {
            format!(
                "{} {} isolated {:?} default {:?} all {:?} {:?}",
                record.get("package").text(),
                record.get("policy").text(),
                record.get("isolated") == &Json::Bool(true),
                record.get("default-features") == &Json::Bool(true),
                record.get("all-features") == &Json::Bool(true),
                record.get("features").texts()
            )
        })
        .collect();
    assert_eq!(
        contexts,
        [
            "al all isolated false default false all true []",
            "d default isolated false default true all false []",
            "e none isolated false default false all false []",
            "e default isolated false default true all false []",
            "e feature:a isolated false default false all false [\"a\"]",
            "e feature:b isolated false default false all false [\"b\"]",
            "l feature:b isolated false default false all false [\"b\"]",
            "n none isolated false default false all false []",
            "p default isolated true default true all false []",
            "p default isolated false default true all false []",
            "s none isolated false default false all false []",
            "s feature:a,b isolated false default false all false [\"a\", \"b\"]",
            "t none isolated false default false all false []",
            "t feature:b isolated false default false all false [\"b\"]",
        ]
    );
}

/// Contract: a failed isolated context names each feature that only the unified
/// context borrows from another member, with the borrowing edge. A private package gives SR4019, an error, for each
/// feature that no edge, default, policy context, or crate requirement enables. A publishable package keeps its
/// features. A feature that an entry under a condition can enable, directly or through the feature of another member,
/// gets no finding, because the plans hold one target: the row of feature contexts of `sr query invariants` lists it as
/// unverified, with that reason. The error alone fails the required `features` check, and the check passes when the
/// feature goes.
/// Catches a failure without its borrowing edge, a report for a used, default, edge-enabled, required, publishable, or
/// conditionally enabled feature, a lost unused feature, an unused feature that passes the required check, and a
/// conditionally enabled feature that the query does not name.
/// Oracle: the fixture by hand. Only `other` enables `extra` of the third-party `dep`, which `pub` uses. `sr ci`
/// fails an obligation whose command fails, with SR5030. The crate that requires `gated` is an example, because a
/// member with a binary keeps each feature.
#[test]
fn isolated_failures_name_borrowed_features_and_unused_private_features_fail() {
    let scratch = Scratch::new("borrowed");
    scratch.root(
        &["pub", "other", "user", "plat", "mid"],
        "\n[policy]\nrequired = [\"features\"]\n",
    );
    scratch.write(
        "vendor/dep/Cargo.toml",
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\nextra = []\n",
    );
    scratch.write(
        "vendor/dep/src/lib.rs",
        "pub fn id() -> u8 {\n    1\n}\n\n#[cfg(feature = \"extra\")]\npub fn extra() -> u8 {\n    2\n}\n",
    );
    scratch.write(
        "pub/subrosa.toml",
        "[package]\nname = \"pub\"\nversion = \"0.1.0\"\nlicense = \"MIT\"\ndescription = \"A package\"\n\
         publish = [\"crates-io\"]\n\n[deps]\ndep = { path = \"../vendor/dep\" }\n\n[features]\nspare = []\n",
    );
    scratch.write("pub/src/lib.rs", "pub fn value() -> u8 {\n    dep::extra()\n}\n");
    scratch.write(
        "other/subrosa.toml",
        "[package]\nname = \"other\"\n\n[deps]\ndep = { path = \"../vendor/dep\", features = [\"extra\"] }\n\n\
         [features]\ndefault = [\"quiet\"]\nquiet = []\nloud = []\nedge = []\ngated = []\ndeep = []\n\n[crates.tool]\nkind = \
         \"example\"\npath = \"src/tool.rs\"\nrequires = [\"gated\"]\n",
    );
    scratch.write("other/src/lib.rs", "pub fn value() -> u8 {\n    dep::extra()\n}\n");
    scratch.write("other/src/tool.rs", "fn main() {}\n");
    // No target of the test has `target_os = "none"`. `allow` keeps those entries from the unused-dependency check.
    // There `plat` takes `bare`, and `mid` takes `win`, which asks `deep` of `other`.
    let none = "when = \"cfg(target_os = \\\"none\\\")\"";
    scratch.write(
        "user/subrosa.toml",
        &format!(
            "[package]\nname = \"user\"\n\n[deps]\nother = [\"edge\"]\nplat = {{ features = [\"bare\"], {none} }}\n\
             mid = {{ features = [\"win\"], {none} }}\n\n[lints]\nunused_crate_dependencies = \"allow\"\n"
        ),
    );
    scratch.write("user/src/lib.rs", "pub fn value() -> u8 {\n    other::value()\n}\n");
    scratch.write(
        "plat/subrosa.toml",
        "[package]\nname = \"plat\"\n\n[features]\nbare = []\n",
    );
    scratch.write("plat/src/lib.rs", "");
    scratch.write(
        "mid/subrosa.toml",
        "[package]\nname = \"mid\"\n\n[deps]\nother = true\n\n[features]\nwin = [\"other/deep\"]\n",
    );
    scratch.write("mid/src/lib.rs", "pub fn value() -> u8 {\n    other::value()\n}\n");
    let output = scratch.sr(&[
        "check",
        "--all-contexts",
        "-p",
        "pub",
        "-p",
        "other",
        "--format",
        "json",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let seen: Vec<String> = (String::from_utf8(output.stdout).unwrap().lines().map(Json::parse))
        .filter_map(|record| match record.get("type").text() {
            "context" => Some(format!(
                "{} {}",
                record.get("package").text(),
                record.get("policy").text()
            )),
            "diagnostic" if record.get("code") != &Json::Null => Some(format!(
                "{} {} {:?}",
                record.get("code").text(),
                record.get("message").text(),
                record.get("notes").texts()
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        seen,
        [
            "other default".to_owned(),
            "pub default".to_owned(),
            "SR5003 build failed · 2 crates had errors (pub, pub) [\"in context `pub: default (isolated)`\", \"`dep` takes \
             feature `extra` from entry `dep` of `other` only in the unified context `pub: default`\"]"
                .to_owned(),
            "pub default".to_owned(),
            "SR4019 feature `loud` of private package `other` is unused in every required context [\"no dependency \
             edge, default, or policy context enables it, and no crate requires it\"]"
                .to_owned(),
        ]
    );
    // Only the entry `mid` of `user`, under its condition, asks `deep` of `other`, through the feature `win` of `mid`.
    let query = scratch.sr(&["query", "invariants", "-p", "other", "--format", "json"]);
    let stdout = String::from_utf8(query.stdout).unwrap();
    let row = (records(&stdout, "invariant").into_iter().map(Json::parse))
        .find(|row| row.get("invariant").text() == "feature-contexts")
        .unwrap_or_else(|| panic!("{stdout}"));
    let found: Vec<&str> = (row.get("findings").items().iter())
        .map(|finding| finding.get("message").text())
        .collect();
    assert_eq!(
        (row.get("result").text(), found, row.get("missing").texts()),
        (
            "violated",
            vec!["feature `loud` of private package `other` is unused in every required context"],
            vec!["feature `deep`: only an entry under a condition enables it, on another target"]
        )
    );
    let ci = |expected: i32| {
        let output = scratch.sr(&["ci", "--format", "json"]);
        assert_eq!(output.status.code(), Some(expected));
        let stdout = String::from_utf8(output.stdout).unwrap();
        let codes: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .map(|diagnostic| diagnostic.get("code").text().to_owned())
            .collect();
        (codes, obligations(&stdout))
    };
    scratch.write("pub/src/lib.rs", "pub fn value() -> u8 {\n    dep::id()\n}\n");
    assert_eq!(
        ci(1),
        (
            vec!["SR4019".to_owned(), "SR5030".to_owned()],
            vec!["features failed".to_owned()]
        )
    );
    let manifest = fs::read_to_string(scratch.0.join("other/subrosa.toml")).unwrap();
    scratch.write("other/subrosa.toml", &manifest.replace("loud = []\n", ""));
    assert_eq!(ci(0), (Vec::new(), vec!["features passed".to_owned()]));
}

/// Contract (missing evidence stays unknown): the unused-feature check plans each
/// member that can reach a selected private package. When that plan fails, the required check fails with its errors, so
/// an unknown feature never passes in silence. A context of the selection that does not plan fails it too. Each failure
/// reports once: a later check reports only the plan failures of the contexts that the context check did not run.
/// Catches a failed plan of another member that drops SR4019 and exits 0, a failed context that passes, and an error
/// that the unused-dependency check, the unused-feature check, or each unit of the plan reports again.
/// Oracle: the fixture by hand. Only the entry of `user` enables both features of the group `backend` of `other`, which
/// the planner refuses (SR4015). The note that names the target triple depends on the host, so the test
/// reads the last note.
#[test]
fn a_plan_that_fails_fails_the_required_feature_check() {
    let scratch = Scratch::new("unplanned");
    scratch.root(&["other", "user"], "");
    scratch.write(
        "other/subrosa.toml",
        "[package]\nname = \"other\"\n\n[features]\na = []\nb = []\nloud = []\n\n[feature-groups]\nbackend = [\"a\", \"b\"]\n",
    );
    scratch.write("other/src/lib.rs", "pub fn value() -> u8 {\n    1\n}\n");
    scratch.write(
        "user/subrosa.toml",
        "[package]\nname = \"user\"\n\n[deps]\nother = [\"a\", \"b\"]\n",
    );
    scratch.write("user/src/lib.rs", "pub fn value() -> u8 {\n    other::value()\n}\n");
    let check = |package: &str| {
        let output = scratch.sr(&["check", "--all-contexts", "-p", package, "--format", "json"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let diagnostics: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .map(|diagnostic| {
                let notes = diagnostic.get("notes").texts();
                format!(
                    "{} {}",
                    diagnostic.get("code").text(),
                    notes.last().copied().unwrap_or_default()
                )
            })
            .collect();
        (output.status.code(), diagnostics)
    };
    let refused = "SR4015 `b`: the entry `other` of `user` requests it";
    assert_eq!(check("other"), (Some(1), vec![refused.to_owned()]));
    assert_eq!(
        check("user"),
        (Some(1), vec!["SR4015 in context `user: default`".to_owned()])
    );
}

/// Contract (feature groups): the unused-feature check never fails where each required context
/// plans. Policy `each` checks `fast` and `small` of the group `backend` of `grp` one at a time, and `a` and `b` each take
/// one of them from `d`. A merged plan of those contexts would enable both members of a group. Each context plans alone,
/// so the required check exits 0, with no SR4015, and each feature that one context enables gets no SR4019.
/// Catches a merged request whose group conflict fails the check, and a feature lost with the failed merged plan.
/// Oracle: the fixture by hand.
#[test]
fn the_unused_feature_check_fails_no_context_that_plans_alone() {
    let scratch = Scratch::new("exclusive");
    scratch.root(&["grp", "d", "a", "b"], "");
    let group = "[features]\nfast = []\nsmall = []\n\n[feature-groups]\nbackend = [\"fast\", \"small\"]\n";
    scratch.write(
        "grp/subrosa.toml",
        &format!("[package]\nname = \"grp\"\n\n{group}\n[policy]\nfeatures = \"each\"\n"),
    );
    scratch.write("grp/src/lib.rs", "");
    scratch.write("d/subrosa.toml", &format!("[package]\nname = \"d\"\n\n{group}"));
    scratch.write("d/src/lib.rs", "pub fn value() -> u8 {\n    1\n}\n");
    for (name, feature) in [("a", "fast"), ("b", "small")] {
        scratch.write(
            &format!("{name}/subrosa.toml"),
            &format!("[package]\nname = \"{name}\"\n\n[deps]\nd = [\"{feature}\"]\n"),
        );
        scratch.write(
            &format!("{name}/src/lib.rs"),
            "pub fn value() -> u8 {\n    d::value()\n}\n",
        );
    }
    let output = scratch.sr(&["check", "--all-contexts", "--format", "json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let codes: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
        .map(|diagnostic| diagnostic.get("code").text().to_owned())
        .collect();
    assert_eq!((output.status.code(), codes), (Some(0), Vec::<String>::new()));
}

/// Contract: the key of a request does not follow the count of its features. So a required
/// check of a package with many features gives the outcome of one with few. Policy `all` with a feature group names
/// each feature of the context `all` in its request. The merged request of the unused-feature check names them again,
/// each with its package. Catches a query key that holds each name. With 1,200 features such a key passes the bound of
/// a query key, and the check fails with a false SR0013. Oracle: the same package with 3 features, and rustc. The
/// library of `subject` compiles only with the last feature on and the second feature of the group off. `subject` names
/// no registry, so it is private: it has one context, which the unused-feature check merges.
#[test]
fn a_context_of_1200_features_gives_the_outcome_of_a_context_of_3() {
    let scratch = Scratch::new("features-key");
    scratch.root(&["subject"], "");
    let lib = "#[cfg(not(feature = \"feature-number-1200\"))]\ncompile_error!(\"the last feature is off\");\n\
               #[cfg(feature = \"feature-number-0002\")]\ncompile_error!(\"the second feature of the group is on\");\n";
    scratch.write("subject/src/lib.rs", lib);
    // The exit code, each diagnostic, and the features of each context of `sr check --all-contexts` of `subject` with
    // the features `numbers`.
    let check = |numbers: &[u32]| {
        let mut manifest = "[package]\nname = \"subject\"\n\n[features]\n".to_owned();
        for number in numbers {
            writeln!(manifest, "feature-number-{number:04} = []").unwrap();
        }
        manifest += "\n[feature-groups]\nbackend = [\"feature-number-0001\", \"feature-number-0002\"]\n\n\
                     [policy]\nfeatures = \"all\"\n";
        scratch.write("subject/subrosa.toml", &manifest);
        let output = scratch.sr(&["check", "--all-contexts", "--format", "json"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let diagnostics: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .map(|diagnostic| format!("{} {}", diagnostic.get("code").text(), diagnostic.get("message").text()))
            .collect();
        let features: Vec<Vec<String>> = (records(&stdout, "context").into_iter().map(Json::parse))
            .map(|context| (context.get("features").texts().into_iter().map(str::to_owned)).collect())
            .collect();
        (output.status.code(), diagnostics, features)
    };
    // The features of the context `all`: each one but the second feature of the group.
    let named = |numbers: &[u32]| -> Vec<String> {
        let names = numbers.iter().filter(|number| **number != 2);
        names.map(|number| format!("feature-number-{number:04}")).collect()
    };
    let (few, many) = (vec![1, 2, 1200], (1..=1200).collect::<Vec<u32>>());
    assert_eq!(check(&few), (Some(0), Vec::new(), vec![named(&few)]));
    assert_eq!(check(&many), (Some(0), Vec::new(), vec![named(&many)]));
}
