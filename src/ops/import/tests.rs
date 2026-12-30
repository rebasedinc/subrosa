use std::{fmt::Write as _, fs, path::Path};

use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    format::edits::{Journal, Wrote, journal},
    sys::rt::Runtime,
};

#[path = "../../../tests/support/inherited.rs"]
mod inherited;

/// The report of `imported` without each line of a file outside the scratch root `fixture` ([`inherited::foreign`]).
fn report<'i>(imported: &'i super::Imported, fixture: &Path) -> Vec<&'i Diagnostic> {
    (imported.report.iter())
        .filter(|line| !inherited::foreign(&line.message, fixture))
        .collect()
}

/// The dependency tables of `dev` and `test` that an import writes for a project with no `[profile]`: the defaults of
/// Cargo, `opt-level = 0` and full debug information.
const DEPS: &str =
    "\n[profile.dev.deps]\nopt-level = 0\ndebug = \"full\"\n\n[profile.test.deps]\nopt-level = 0\ndebug = \"full\"\n";

/// Cargo imports take dependency features from the selected packages.
const POLICY: &str = "\n[policy]\nunify-exempt = [\"*\"]\n\n[policy.supply-chain]\nscope = \"full-lock\"\nregistry-advisories-only = true\ncargo-policy = {}\n";

fn write_files(root: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

fn import_at(root: &Path) -> Result<super::Imported, Vec<Diagnostic>> {
    Runtime::new().unwrap().run(async |runtime| {
        super::import(
            runtime,
            root,
            &Default::default(),
            &[("index".to_owned(), String::new()), ("dist".to_owned(), String::new())],
        )
        .await
    })
}

/// Translation fixtures can use an unavailable registry. Inspect the proposed bytes before validation.
type Files = std::collections::BTreeMap<String, String>;

fn proposed(root: &Path) -> (super::Imported, Files) {
    proposals(
        root,
        &Default::default(),
        &[("index".into(), String::new()), ("dist".into(), String::new())],
    )
    .unwrap()
}

fn proposals(
    root: &Path,
    env: &super::Variables,
    set: &[(String, String)],
) -> Result<(super::Imported, Files), Vec<Diagnostic>> {
    Runtime::new().unwrap().run(async |runtime| {
        let mut engine = super::Engine::new(runtime, env.clone());
        let plan = super::plan(runtime, &mut engine, root, (env, set)).await?;
        let mut files: Files = plan
            .translation
            .files
            .iter()
            .map(|(dir, text)| (super::project::display(Path::new(dir), crate::MANIFEST), text.clone()))
            .collect();
        if let Some(lock) = &plan.translation.locks.independent {
            files.insert("subrosa.fuzz.lock".to_owned(), super::lock::write(lock));
        }
        let dest = plan.root.clone();
        let (mut imported, lines) = super::write(runtime, engine, plan, (&dest, env, set), None).await?;
        imported.report = super::import::ordered(lines);
        Ok((imported, files))
    })
}

/// Independent Cargo workspaces can patch the same package. Each lock must keep the source and version of its own root.
/// A failure in the second domain must leave the first domain and both Cargo manifests intact.
#[test]
fn independent_patch_sources_survive_import() {
    let cargo = "[package]\nname = \"app\"\nversion = \"1.0.0\"\n[dependencies]\nitoa = \"1\"\n\
                 [patch.crates-io]\nitoa = { path = \"vendor\" }\n";
    let fuzz = "[package]\nname = \"runner\"\nversion = \"0.0.0\"\n[package.metadata]\ncargo-fuzz = true\n\
                [workspace]\nmembers = [\".\"]\n";
    for (requirement, expected) in [
        ("", None),
        ("itoa = \"1\"\n", Some("1.0.98")),
        ("missing = \"1\"\n", None),
    ] {
        let root = crate::scratch::Scratch::new("patch-domains").unwrap();
        let patch = if expected.is_some() {
            "[patch.crates-io]\nitoa = { path = \"local\" }\n"
        } else {
            ""
        };
        let other = format!("{fuzz}[dependencies]\n{requirement}{patch}");
        write_files(
            &root,
            &[
                ("Cargo.toml", cargo),
                ("src/lib.rs", ""),
                (
                    "vendor/Cargo.toml",
                    "[package]\nname = \"itoa\"\nversion = \"1.0.99\"\n",
                ),
                ("vendor/src/lib.rs", ""),
                ("fuzz/Cargo.toml", &other),
                ("fuzz/src/lib.rs", ""),
                (
                    "fuzz/local/Cargo.toml",
                    "[package]\nname = \"itoa\"\nversion = \"1.0.98\"\n",
                ),
                ("fuzz/local/src/lib.rs", ""),
            ],
        );
        let locked = |version: &str| format!("version = 4\n[[package]]\nname='itoa'\nversion='{version}'\n");
        fs::write(root.join("Cargo.lock"), locked("1.0.99")).unwrap();
        if let Some(version) = expected {
            fs::write(root.join("fuzz/Cargo.lock"), locked(version)).unwrap();
        }
        let imported = import_at(&root).unwrap();
        let read = |file: &str| fs::read_to_string(root.join(file)).unwrap();
        let errors: Vec<_> = imported
            .report
            .iter()
            .filter(|line| line.severity == crate::diagnostic::Severity::Error)
            .collect();
        if requirement.starts_with("missing") {
            assert_eq!(
                errors.iter().map(|line| line.code).collect::<Vec<_>>(),
                ["SR6006"],
                "{imported:?}"
            );
            for file in ["subrosa.toml", "fuzz/subrosa.toml", "subrosa.lock", "subrosa.fuzz.lock"] {
                assert!(!root.join(file).exists(), "{file}");
            }
            assert_eq!((read("Cargo.toml"), read("fuzz/Cargo.toml")), (cargo.to_owned(), other));
            assert_eq!(read("Cargo.lock"), locked("1.0.99"));
        } else {
            assert!(errors.is_empty(), "{errors:?}");
            assert!(read("subrosa.lock").contains("[package.\"itoa 1 (path vendor)\"]\nversion = \"1.0.99\""));
            let lock = read("subrosa.fuzz.lock");
            if let Some(version) = expected {
                assert!(
                    lock.contains(&format!(
                        "[package.\"itoa 1 (path fuzz/local)\"]\nversion = \"{version}\""
                    )),
                    "{lock}"
                );
            } else {
                assert!(!lock.contains("itoa"), "{lock}");
            }
        }
    }
}

/// Cargo can give a library the same name as an external dependency. Without the registry, xml-rs import fails with SR1007.
#[test]
fn an_import_keeps_a_registry_dependency_with_the_name_of_its_library() {
    let root = crate::scratch::Scratch::new("library-dependency").unwrap();
    write_files(
        &root,
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"xml-rs\"\nversion = \"1.0.0\"\nedition = \"2021\"\n[lib]\nname = \"xml\"\n[dependencies]\nxml1 = { version = \"1\", package = \"xml\" }\n",
            ),
            ("src/lib.rs", "pub use xml1::*;\n"),
        ],
    );
    let (_, files) = proposed(&root);
    let manifest = &files["subrosa.toml"];
    assert_eq!(
        manifest.lines().find(|line| line.starts_with("xml1 = ")),
        Some("xml1 = { version = \"1\", registry = \"crates-io\", package = \"xml\" }"),
    );
}

fn report_lines(imported: &super::Imported, root: &Path) -> Vec<(&'static str, String)> {
    report(imported, root)
        .into_iter()
        .map(|line| (line.code, line.message.clone()))
        .collect()
}

fn conversion(code: &'static str, what: &str) -> (&'static str, String) {
    (code, format!("{what} is not imported as written"))
}

fn cargo_workspace(root: &Path) {
    const FILES: &[(&str, &str)] = &[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/a*p\", \"crates/c?re*\"]\nresolver = \"2\"\n\n\
             [workspace.package]\nedition = \"2021\"\nlicense = \"MIT\"\nversion = \"0.9.0\"\npublish = false\n\n\
             [workspace.dependencies]\ncore = { path = \"crates/core\" }\noutside = { path = \"../outside\" }\n\
             serde = { version = \"1.0\", features = [\"derive\", \"rc\"] }\n\
             json = { package = \"serde_json\", version = \"1\" }\njson2 = { package = \"serde_json\", version = \"1.0.100\" }\n\n\
             [workspace.lints.rust]\nunsafe_code = \"forbid\"\nunexpected_cfgs = { level = \"warn\", priority = -1, \
             check-cfg = ['cfg(fast, slow)', 'cfg(target_os, values(\"custom\"))', 'cfg(mode, values(\"a\"))', \
             'cfg(mode, values(\"b\", \"a\"))', 'cfg(slow, values(none(), \"x\"))'] }\n\n\
             [workspace.metadata.docs]\nall = true\n\n\
             [patch.crates-io]\ncore = { path = \"crates/core\" }\n\n\
             [patch.other]\ncore = { path = \"crates/core\" }\n\n\
             [profile.release]\nlto = true\nopt-level = 3\ndebug = \"limited\"\ncodegen-units = 16\npanic = \"abort\"\n\
             strip = \"symbols\"\n\n[profile.dev]\nopt-level = \"s\"\ndebug = \"line-tables-only\"\nlto = \"off\"\n\
             strip = \"none\"\noverflow-checks = false\n\n\
             [profile.dist]\ninherits = \"bench\"\ndebug = true\nlto = \"thin\"\nstrip = true\n\n\
             [profile.profiling]\ninherits = \"release\"\ndebug = 0\nstrip = \"debuginfo\"\nlto = \"yes\"\n\n\
             [profile.test]\ndebug = \"none\"\n\n[profile.bench]\ndebug = \"full\"\nlto = false\n\n\
             [profile.fast]\ninherits = \"dev\"\nopt-level = 2\n",
        ),
        (
            "crates/core/Cargo.toml",
            "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition.workspace = true\nlicense.workspace = true\n\
             autotests = false\n\n[lib]\ncrate-type = [\"cdylib\", \"rlib\"]\ndoctest = false\n\n[dependencies]\n\
             serde = { workspace = true, optional = true, features = [\"derive\"] }\njson.workspace = true\n\
             json2.workspace = true\n\
             tracing = { version = \"0.1\", optional = true }\n\n\
             [target.'cfg(unix)'.dependencies]\nlibc = \"0.2\"\nnix = { version = \"0.29\", optional = true }\n\
             tracing = { version = \"0.1\", optional = true, features = [\"std\"] }\n\n\
             [target.'cfg(windows)'.dependencies]\nlibc = \"0.2\"\n\n\
             [target.'cfg(all(not(miri), not(test), not(core_use_libc)))'.dependencies]\nmemchr = \"2\"\n\n\
             [features]\nstd = [\"serde?/std\"]\njson = [\"serde/derive\"]\nposix = [\"nix/fs\"]\n\
             trace = [\"tracing/log\"]\ntracing = [\"trace\"]\n\n\
             [lints]\nworkspace = true\n\n\
             [[test]]\nname = \"smoke\"\npath = \"tests/smoke.rs\"\nrequired-features = [\"json\", \"serde/derive\"]\n",
        ),
        ("crates/core/src/lib.rs", ""),
        ("crates/core/tests/smoke.rs", ""),
        ("crates/core/benches/speed.rs", ""),
        ("crates/.hidden/Cargo.toml", "[package]\nname = \"hidden\"\n"),
        ("crates/other/Cargo.toml", "[package]\nname = \"other\"\n"),
        ("crates/notes/notes.txt", ""),
        (
            "crates/app/Cargo.toml",
            "[package]\nname = \"app\"\npublish.workspace = true\nauthors = [\"a\"]\ndefault-run = \"app\"\n\n[lib]\nedition = \"2021\"\n\n\
             [dependencies]\ncore = \"0.1\"\nlog = \"0.4\"\nserde.workspace = true\n\n[target.'cfg(unix)'.dependencies]\n\
             log = { version = \"0.4\", features = [\"std\"], optional = true }\n\
             serde = { workspace = true, default-features = false }\n\n\
             [target.'cfg(any())'.dependencies]\nphantom = { version = \"1\", optional = true }\n\n\
             [features]\nshadow = [\"dep:phantom\"]\n\n\
             [dev-dependencies]\ncore = { version = \"0.1\", registry = \"other\" }\nphantom = \"1\"\n\n\
             [build-dependencies]\ncore = { git = \"https://example.com/core/\", tag = \"v1\", artifact = \"cdylib\", target = \"target\", lib = true }\n",
        ),
        ("crates/app/src/lib.rs", ""),
        ("crates/app/src/main.rs", ""),
        ("crates/app/tests/flow/main.rs", ""),
        (
            "rust-toolchain.toml",
            "[toolchain]\nchannel = \"1.90.0\"\ncomponents = [\"clippy\"]\ntargets = [\"wasm32-unknown-unknown\"]\n",
        ),
        ("Cargo.lock", ""),
        (
            ".cargo/config.toml",
            "[registry]\nglobal-min-publish-age = \"3 days\"\n\n[registries.corp]\nmin-publish-age = \"0\"\n\
             index = \"sparse+https://corp.example/index/\"\n\
             credential-provider = [\"cargo-credential-corp\", \"--account\", \"a\"]\n\n\
             [registries.other]\nmin-publish-age = \"1 month\"\n\n[registries.bad]\nmin-publish-age = \"soon\"\n\n\
             [registries.legacy]\nindex = \"https://git.example/index\"\n\n\
             [source.crates-io]\nreplace-with = \"mirror\"\n\n\
             [source.mirror]\nregistry = \"sparse+https://mirror.example/index/\"\n\n\
             [source.corp-src]\nregistry = \"sparse+https://corp.example/index\"\nreplace-with = \"corp-chain\"\n\n\
             [source.corp-chain]\nregistry = \"sparse+https://chain.example/index/\"\nreplace-with = \"corp-mirror\"\n\n\
             [source.corp-mirror]\nregistry = \"sparse+https://corp-mirror.example/index/\"\n\n\
             [build]\njobs = 2\n",
        ),
    ];
    write_files(root, FILES);
}

/// The imported workspace preserves package settings and reports each setting that needs a team decision.
/// The expected manifests and messages come from the Cargo fixture. Dropping a package setting or a required
/// team decision changes them.
#[test]
fn a_cargo_workspace_imports_with_a_complete_report() {
    let root = crate::scratch::Scratch::new("cargo-import").unwrap();
    cargo_workspace(&root);
    let (imported, files) = proposed(&root.join("crates/app"));
    let read = |path: &str| files[path].clone();
    let machine: Vec<&str> = (report(&imported, &root).into_iter())
        .filter(|line| line.code == "SR3006")
        .flat_map(|line| line.notes.iter().map(String::as_str))
        .collect();
    let add =
        |line: &str| format!("it is machine policy, which no project sets: add `{line}` to the machine config file");
    assert_eq!(
        machine,
        [
            add("jobs = \"2\""),
            add("registries.corp.credential-provider = \"cargo-credential-corp --account a\""),
            add("registries.corp.mirror = \"sparse+https://corp-mirror.example/index/\""),
            add("index = \"sparse+https://mirror.example/index/\""),
        ]
    );
    let mut lines = report_lines(&imported, &root);
    // Both sources lack metadata. The resolver reports the first answer it receives.
    let (code, unavailable) = lines.pop().unwrap();
    assert_eq!(code, "SR6006");
    assert!(
        matches!(
            unavailable.as_str(),
            "the metadata of the registry `crates-io` is not available on this machine"
                | "the metadata of the git repository `https://example.com/core/` is not available on this machine"
        ),
        "{unavailable}"
    );
    assert_eq!(
        lines,
        [
            conversion("SR3002", ".cargo/config.toml: `registries.bad.min-publish-age`"),
            conversion("SR3002", ".cargo/config.toml: `registries.legacy.index`"),
            conversion("SR3002", ".cargo/config.toml: `source.corp-chain.replace-with`"),
            conversion("SR3002", "Cargo.toml: `package` of `workspace.dependencies.json2`"),
            conversion("SR3003", "Cargo.toml: `patch.other.core`"),
            conversion("SR3002", "Cargo.toml: `profile.profiling.lto`"),
            conversion("SR3002", "Cargo.toml: `profile.profiling.strip`"),
            conversion("SR3002", "crates/app/Cargo.toml: `package.authors`"),
            conversion("SR3002", "crates/core/Cargo.toml: `check-cfg = cfg(fast, slow)`"),
            conversion("SR3006", ".cargo/config.toml: `build.jobs`"),
            conversion("SR3006", ".cargo/config.toml: `registries.corp.credential-provider`"),
            conversion("SR3006", ".cargo/config.toml: `source.corp-src.replace-with`"),
            conversion("SR3006", ".cargo/config.toml: `source.crates-io.replace-with`"),
            conversion("SR3004", ".cargo/config.toml: `registries.other.min-publish-age`"),
            conversion("SR3004", ".cargo/config.toml: `registry.global-min-publish-age`"),
            conversion("SR3004", "Cargo.toml: `profile.dist.inherits`"),
            conversion("SR3004", "Cargo.toml: `profile.profiling.inherits`"),
            conversion("SR3004", "Cargo.toml: `workspace.resolver`"),
            conversion("SR3004", "crates/app/Cargo.toml: `default-features = false` of `serde`"),
            conversion("SR3004", "crates/core/Cargo.toml: `core_use_libc` in `[cfg]`"),
            conversion("SR3004", "crates/core/Cargo.toml: `test` in the platform of `memchr`"),
        ]
    );
    assert_eq!(
        read("subrosa.toml"),
        "[workspace]\nmembers = [\"crates/app\", \"crates/core\"]\nedition = \"2021\"\n\
         version = \"0.9.0\"\npublish = []\n\n[workspace.deps]\noutside = { path = \"../outside\" }\n\
         serde = { version = \"1.0\", features = [\"derive\", \"rc\"] }\nserde_json = \"1\"\n\n\
         [workspace.metadata.docs]\nall = true\n\n\
         [lints]\nunsafe_code = \"forbid\"\nunexpected_cfgs = { level = \"warn\", priority = -1 }\n\n\
         [profile.release]\nlto = \"fat\"\nopt-level = 3\ndebug = \"limited\"\ncodegen-units = 16\npanic = \"abort\"\nstrip = true\n\n\
         [profile.dev]\nopt-level = \"s\"\ndebug = \"line-tables\"\nlto = \"off\"\nstrip = false\n\
         overflow-checks = false\n\n[profile.dev.deps]\nopt-level = \"s\"\ndebug = \"line-tables\"\n\n\
         [profile.dist]\nopt-level = 3\ncodegen-units = 16\npanic = \"abort\"\ndebug = \"full\"\nlto = \"thin\"\nstrip = true\n\n\
         [profile.profiling]\nopt-level = 3\ncodegen-units = 16\npanic = \"abort\"\ndebug = \"none\"\nframe-pointers = false\n\n\
         [profile.test]\nopt-level = \"s\"\nlto = \"off\"\nstrip = false\noverflow-checks = false\ndebug = \"none\"\n\n\
         [profile.test.deps]\nopt-level = \"s\"\ndebug = \"none\"\n\n\
         [profile.bench]\nopt-level = 3\ncodegen-units = 16\npanic = \"abort\"\nstrip = true\ndebug = \"full\"\nlto = false\n\n\
         [profile.fast]\ninherits = \"dev\"\nopt-level = 2\n\n[profile.fast.deps]\nopt-level = 2\ndebug = \"line-tables\"\n\n[patch]\ncore = { path = \"crates/core\", from = \"crates-io\", domain = \"default\" }\n\n\
         [toolchain]\nchannel = \"1.90.0\"\ncomponents = [\"clippy\"]\nstd = [\"wasm32-unknown-unknown\"]\n\n\
         [registries]\ncorp = { index = \"sparse+https://corp.example/index/\" }\n\n[policy]\nunify-exempt = [\"*\"]\nmin-publish-age = \"31 days\"\n\n[[policy.allow.publish-age]]\nregistry = \"corp\"\n\
         reason = \"imported\"\n\
         \n[policy.supply-chain]\nscope = \"full-lock\"\nregistry-advisories-only = true\ncargo-policy = {}\n"
    );
    assert_eq!(
        read("crates/app/subrosa.toml"),
        "[package]\nname = \"app\"\nversion = \"0.0.0\"\nedition = \"2015\"\ndefault-run = \"app\"\n\n[deps]\ncore = { member = \"core\", version = \"0.1\" }\n\
         log = [{ version = \"0.4\" }, { version = \"0.4\", features = [\"std\"], optional = true, when = \"cfg(unix)\" }]\n\
         serde = [{}, { when = \"cfg(unix)\" }]\n\
         phantom = { version = \"1\", optional = true, when = \"cfg(any())\" }\n\n\
         [test-deps]\ncore = { member = \"core\", version = \"0.1\" }\nphantom = \"1\"\n\n[build-deps]\ncore = { git = \"https://example.com/core/\", tag = \"v1\", artifact = \"cdylib\", target = \"target\", lib = true }\n\n[features]\nshadow = [\"dep:phantom\"]\nlog = [\"dep:log\"]\n\n\
         [crates.flow]\nkind = \"test\"\npath = \"tests/flow/main.rs\"\n\n\
         [crates.app]\nkind = \"lib\"\nedition = \"2021\"\n\n[lints]\nworkspace = false\n"
    );
    assert_eq!(
        read("crates/core/subrosa.toml"),
        "[package]\nname = \"core\"\nversion = \"0.1.0\"\nlicense = \"MIT\"\npublish = true\n\
         discover = [\"lib\", \"bin\", \"bench\", \"example\", \"build\"]\n\n[deps]\n\
         serde = { optional = true }\njson = { package = \"serde_json\" }\n\
         json2 = { version = \"1.0.100\", registry = \"crates-io\", package = \"serde_json\" }\n\
         tracing = [{ version = \"0.1\", optional = true }, \
         { version = \"0.1\", features = [\"std\"], optional = true, when = \"cfg(unix)\" }]\n\
         libc = [{ version = \"0.2\", when = \"cfg(unix)\" }, { version = \"0.2\", when = \"cfg(windows)\" }]\n\
         nix = { version = \"0.29\", optional = true, when = \"cfg(unix)\" }\n\
         memchr = { version = \"2\", when = \"cfg(all(not(miri), not(false), not(core_use_libc)))\" }\n\n[features]\nstd = [\"serde/std\"]\n\
         json = [\"dep:serde/derive\"]\nposix = [\"dep:nix/fs\"]\n\
         trace = [\"dep:tracing/log\"]\ntracing = [\"trace\"]\n\
         serde = [\"dep:serde\"]\nnix = [\"dep:nix\"]\n\n\
         [crates.speed]\nkind = \"bench\"\nharness = true\n\n[crates.core]\n\
         kind = [\"cdylib\", \"lib\"]\ncrate-type = [\"rlib\"]\ndoctest = false\n\n[crates.smoke]\nkind = \"test\"\npath = \"tests/smoke.rs\"\nrequires = [\"json\", \"serde/derive\"]\n\n\
         [cfg]\nfast = []\nslow = [\"x\"]\ntarget_os = [\"custom\"]\nmode = [\"a\", \"b\"]\ncore_use_libc = []\n"
    );
}

/// Multiple Cargo test crates retain their layout. An invalid member keeps the existing root and sibling manifests.
/// The fixture supplies two Cargo test targets and one invalid manifest. Import must keep the original files
/// after SR1005.
#[test]
fn cargo_test_layout_and_failed_imports_keep_existing_manifests() {
    let root = crate::scratch::Scratch::new("cargo-import").unwrap();
    cargo_workspace(&root);
    let app = "[package]\nname = \"app\"\n\n[dependencies]\n\
               fork = { git = \"https://example.com/fork\", tag = \"v1\", package = \"core\" }\n\
               third = { version = \"0.1\", registry = \"third\", package = \"core\" }\n\
               old = { version = \"0.1\", package = \"app\" }\nlocal = { version = \"0.1\" }\n";
    fs::write(root.join("crates/app/Cargo.toml"), app).unwrap();
    // A second test crate where Cargo discovers it keeps the test layout of Cargo, the legacy form.
    fs::write(root.join("crates/app/tests/other.rs"), "").unwrap();
    let dirs = ["", "crates/app", "crates/core"];
    let (imported, files) = proposed(&root.join("crates/app"));
    let read = |path: &str| files[path].clone();
    assert_eq!(
        read("crates/app/subrosa.toml"),
        "[package]\nname = \"app\"\nversion = \"0.0.0\"\nedition = \"2015\"\ntest-layout = \"cargo\"\n\n[deps]\n\
         fork = { git = \"https://example.com/fork\", tag = \"v1\", package = \"core\" }\n\
         third = { version = \"0.1\", registry = \"third\", package = \"core\" }\n\
         old = { version = \"0.1\", registry = \"crates-io\", package = \"app\" }\nlocal = \"0.1\"\n\n\
         [lints]\nworkspace = false\n"
    );
    let legacy: Vec<(&str, &[String])> = (report(&imported, &root).into_iter())
        .filter(|line| line.code == "SR3010")
        .map(|line| (line.message.as_str(), &line.notes[..]))
        .collect();
    let notes = [
        "run `sr fix` to remove `test-layout` and combine compatible tests in `tests/main.rs`".to_owned(),
        "subrosa removes the legacy form `test-layout = \"cargo\"` one year after v1".to_owned(),
    ];
    let message = "crates/app/Cargo.toml: the test layout of `app` is not imported as written";
    assert_eq!(legacy, [(message, &notes[..])]);
    // The root and `core` keep the bytes of the plan, which the failed import did not write, so they stay. The manifest
    // of `app` goes.
    let app = "[package]\nname = \"app\"\n\n[dependencies]\n_x = \"0.1\"\n";
    fs::write(root.join("crates/app/Cargo.toml"), app).unwrap();
    for file in ["subrosa.toml", "crates/core/subrosa.toml"] {
        fs::write(root.join(file), &files[file]).unwrap();
    }
    assert_eq!(import_at(&root.join("crates/app")).unwrap_err()[0].code, "SR1005");
    assert_eq!(
        dirs.map(|dir| root.join(dir).join("subrosa.toml").exists()),
        [true, false, true]
    );
}

/// Workspace members retain publication rules, root-relative paths, lints, and inherited profiles.
/// The Cargo fixture supplies the expected inherited values. A skipped inheritance would change a member's
/// lints, version, or publication.
#[test]
fn cargo_workspace_members_inherit_their_root_settings() {
    let root = crate::scratch::Scratch::new("cargo-import").unwrap();
    // A second workspace publishes, has no lints, and excludes `vendor/` but not its explicit member. Cargo tests of
    // `vendored` receive feature `a` from `p`. Reports name that feature and `p`, excluding `keep`, which enables no
    // feature (tokio-util). A path dependency inside the root adds a member, but an unused shared path does not. The
    // excluded `vendor/gone` has no manifest, so it does not lower. Member `vendor/keep` inherits root-relative
    // `side`. It writes `copy`, a package sharing a member name, relative to its own directory. A library with
    // another name or path is declared, and native does not discover one.
    write_files(
        &root,
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"vendor/keep\"]\nexclude = [\"./vendor/\"]\n\n\
             [workspace.package]\npublish = true\n\n\
             [workspace.dependencies]\ntool = { path = \"tool\" }\nvendored = { path = \"./vendored\" }\n\
             side = { path = \"vendor/side\" }\ncopy = { path = \"vendor/copy\", package = \"vendored\" }\n\
             old = { version = \"0.1\", package = \"vendored\", features = [\"a\"], default-features = false }\n\
             fork = { git = \"https://example.com/v\", tag = \"v1\", package = \"vendored\" }\n\
             lean = { version = \"1\", features = [\"x\"], default-features = false }\n\n\
             [package]\nname = \"p\"\nlicense = \"MIT\"\ndescription = \"p\"\nkeywords = [\"x\"]\n\n[lib]\nname = \"other\"\n\n\
             [dependencies]\ngone = { path = \"vendor/gone\" }\nvendored = { workspace = true, features = [\"a\"] }\n\n\
             [profile.dist]\ninherits = \"test\"\n\n[profile.dev]\nopt-level = 1\n\n\
             [workspace.lints.rust]\nunused_imports = \"warn\"\nunsafe_code = \"forbid\"\nmissing_docs = \"warn\"\n\n\
             [lints.rust]\nunsafe_code = \"forbid\"\nmissing_docs = \"allow\"\ndead_code = \"deny\"\n",
            ),
            (
                "vendor/keep/Cargo.toml",
                "[package]\nname = \"keep\"\npublish = false\n\n[dependencies]\nside.workspace = true\n\
             copy.workspace = true\nold = { workspace = true, features = [\"b\"] }\nfork.workspace = true\n\
             vendored.workspace = true\nlean = { workspace = true, features = [\"x\", \"y\"], default-features = true }\n\n\
             [lints]\nworkspace = true\n",
            ),
            ("vendor/side/Cargo.toml", "[package]\nname = \"side\"\n"),
            ("vendor/copy/Cargo.toml", "[package]\nname = \"vendored\"\n"),
            (
                "vendored/Cargo.toml",
                "[package]\nname = \"vendored\"\npublish = false\n\n[lib]\npath = \"src/v.rs\"\n\n[features]\na = []\n\n\
             [lints]\nworkspace = true\n",
            ),
            ("vendored/tests/it.rs", ""),
        ],
    );
    let (imported, files) = proposed(&root);
    let read = |path: &str| files[path].clone();
    assert_eq!(
        report_lines(&imported, &root),
        [
            conversion("SR3002", "Cargo.toml: `./vendor/` of `workspace.exclude`"),
            conversion("SR3004", "Cargo.toml: `profile.dist.inherits`"),
            conversion("SR3004", "Cargo.toml: the default `resolver = \"1\"`"),
            conversion(
                "SR3004",
                "vendored/Cargo.toml: the features `a` of the tests of `vendored`"
            ),
            ("SR3005", "dependency package `vendor/gone` does not lower".to_owned())
        ]
    );
    assert_eq!(
        report(&imported, &root)[3].notes,
        [
            "Cargo builds each member in one build, so the tests of `vendored` get the features that `p` enable. subrosa \
             builds them with the features that the request names (`--features`)"
        ]
    );
    assert_eq!(
        (
            read("subrosa.toml"),
            read("vendored/subrosa.toml"),
            read("vendor/keep/subrosa.toml")
        ),
        (
            "[workspace]\nmembers = [\"vendor/keep\", \"vendored\"]\ndefault-members = [\"p\"]\npublish = true\n\n\
             [workspace.deps]\ntool = { path = \"tool\" }\nside = { path = \"vendor/side\" }\n\
             lean = { version = \"1\", features = [\"x\"], default-features = false }\n\n\
             [lints]\nunsafe_code = \"forbid\"\nmissing_docs = \"allow\"\ndead_code = \"deny\"\n\n\
             [profile.dist]\nopt-level = 1\ndebug = \"full\"\noverflow-checks = true\ndebug-assertions = true\n\
             lto = false\ncodegen-units = 256\nstrip = false\n\n[profile.dev]\nopt-level = 1\n\n[profile.dev.deps]\nopt-level = 1\ndebug = \"full\"\n\n\
             [profile.test]\nopt-level = 1\n\n[profile.test.deps]\nopt-level = 1\ndebug = \"full\"\n\n[policy]\nunify-exempt = [\"*\"]\n\n[policy.supply-chain]\nscope = \"full-lock\"\nregistry-advisories-only = true\ncargo-policy = {}\n\n[package]\nname = \"p\"\n\
             version = \"0.0.0\"\nedition = \"2015\"\nlicense = \"MIT\"\ndescription = \"p\"\nkeywords = [\"x\"]\n\
             publish = []\ndiscover = [\"bin\", \"test\", \"bench\", \"example\", \"build\"]\n\n\
             [deps]\ngone = { path = \"vendor/gone\" }\nvendored = { member = \"vendored\", version = \"*\", features = [\"a\"] }\n\n\
             [crates.other]\nkind = \"lib\"\npath = \"src/lib.rs\"\n"
                .to_owned(),
            "[package]\nname = \"vendored\"\nversion = \"0.0.0\"\nedition = \"2015\"\npublish = []\n\
             discover = [\"bin\", \"test\", \"bench\", \"example\", \"build\"]\n\n[features]\na = []\n\n\
             [crates.it]\nkind = \"test\"\npath = \"tests/it.rs\"\n\n\
             [crates.vendored]\nkind = \"lib\"\npath = \"src/v.rs\"\n\n\
             [lints]\nworkspace = false\nunused_imports = \"warn\"\nunsafe_code = \"forbid\"\nmissing_docs = \"warn\"\n"
                .to_owned(),
            "[package]\nname = \"keep\"\nversion = \"0.0.0\"\nedition = \"2015\"\npublish = []\n\n[deps]\nside = true\n\
             copy = { path = \"../../vendor/copy\", package = \"vendored\" }\n\
             old = { version = \"0.1\", registry = \"crates-io\", package = \"vendored\", features = [\"a\", \"b\"], \
             default-features = false }\nfork = { git = \"https://example.com/v\", tag = \"v1\", package = \"vendored\" }\n\
             vendored = { member = \"vendored\", version = \"*\" }\nlean = { features = [\"y\"], default-features = true }\n\n\
             [lints]\nworkspace = false\nunused_imports = \"warn\"\nunsafe_code = \"forbid\"\nmissing_docs = \"warn\"\n"
                .to_owned()
        )
    );
}

/// Contract: a Cargo profile with the name of a native profile keeps the settings that it has with Cargo. Catches the
/// `strip` and the single codegen unit of the native `dist` in a project of cargo-dist: a panic of its release then names
/// no function. Oracle: the profile that `dist init` writes, and the defaults of `release` in the Cargo book, by hand.
#[test]
fn a_cargo_profile_with_a_native_name_keeps_the_settings_of_cargo() {
    let root = crate::scratch::Scratch::new("import-dist").unwrap();
    let package =
        "[package]\nname = \"p\"\npublish = false\n\n[profile.dist]\ninherits = \"release\"\nlto = \"thin\"\n";
    write_files(&root, &[("Cargo.toml", package), ("src/lib.rs", "")]);
    let text = &proposed(&root).1["subrosa.toml"];
    let profile = "\n[profile.dist]\nlto = \"thin\"\ncodegen-units = 16\nstrip = false\n\n";
    assert!(text.contains(profile), "{text}");
}

/// An absolute or relative member outside the root produces a diagnostic and writes no manifest there.
/// The fixture names the same external package with two path spellings. Writing its manifest would change files
/// outside the workspace.
#[test]
fn cargo_import_keeps_members_inside_the_root() {
    let root = crate::scratch::Scratch::new("cargo-import").unwrap();
    let ws = root.join("ws");
    fs::create_dir(&ws).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"up\"\nworkspace = \"ws\"\n",
    )
    .unwrap();
    for member in ["./..", &root.display().to_string()] {
        fs::write(ws.join("Cargo.toml"), format!("[workspace]\nmembers = [{member:?}]\n")).unwrap();
        let errors = import_at(&ws).unwrap_err();
        assert_eq!(errors[0].code, "SR1011");
        assert!(errors[0].message.contains(member), "{errors:?}");
        assert!(!root.join("subrosa.toml").exists());
        assert!(!ws.join("subrosa.toml").exists());
    }
}

/// Import from an excluded package must leave its parent workspace intact. Cargo treats the package as its own root.
#[test]
fn importing_an_excluded_package_preserves_the_parent_workspace() {
    let root = crate::scratch::Scratch::new("excluded-import").unwrap();
    let parent = "[workspace]\nmembers = ['crates/*']\nexclude = ['crates/launcher']\n";
    write_files(
        &root,
        &[
            ("Cargo.toml", parent),
            (
                "crates/launcher/Cargo.toml",
                "[package]\nname = 'launcher'\nversion = '1.0.0'\n",
            ),
            ("crates/launcher/src/main.rs", "fn main() {}\n"),
        ],
    );
    let package = root.join("crates/launcher");
    let imported = import_at(&package).unwrap();
    assert_eq!(imported.root.canonicalize().unwrap(), package.canonicalize().unwrap());
    assert_eq!(imported.written, ["subrosa.toml"]);
    assert_eq!(fs::read_to_string(root.join("Cargo.toml")).unwrap(), parent);
    assert!(!root.join("subrosa.toml").exists());
}

/// A lone package keeps named targets and forwards features to test dependencies. Import reports unsupported patches.
/// The fixture declares the target names and unsupported settings. Import must neither discard targets nor
/// apply the unsupported keys.
#[test]
fn cargo_import_preserves_lone_package_targets_and_dependencies() {
    let root = crate::scratch::Scratch::new("cargo-import").unwrap();
    // A lone package keeps its path dependency outside the workspace. Its test, example, and bench keep their names.
    // A dependency on the package itself needs its library.
    write_files(
        &root,
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\nkeywords = [\"x\"]\n\n\
             [dependencies]\ninner = { path = \"inner\" }\n\n[dev-dependencies]\nprobe = { path = \"probe\" }\na = { path = \".\", features = [\"full\"] }\n\n\
             [features]\nfull = [\"probe/fast\"]\n\n\
             [[test]]\nname = \"client\"\nrequired-features = [\"full\"]\n\n\
             [[example]]\nname = \"client\"\nrequired-features = [\"full\"]\n\n\
             [[test]]\nname = \"deep\"\npath = \"tests/deep/describe.rs\"\n\n\
             [[bench]]\nname = \"deep\"\npath = \"benches/deep/describe.rs\"\nharness = false\n\n\
             [patch.other]\nlog = { git = \"https://example.com/log\" }\n\n\
             [replace]\n\"log:0.4.0\" = { git = \"https://example.com/log\" }\n\n[lints.rust]\nunsafe_code = \"forbid\"\n",
            ),
            ("inner/Cargo.toml", "[package]\nname = \"inner\"\n"),
            (
                "probe/Cargo.toml",
                "[package]\nname = \"probe\"\n\n[features]\nfast = []\n",
            ),
            ("tests/client.rs", ""),
            ("examples/client.rs", ""),
            ("tests/deep/describe.rs", ""),
            ("benches/deep/describe.rs", ""),
        ],
    );
    let (imported, files) = proposed(&root);
    assert!(!root.join("subrosa.toml").exists());
    assert_eq!(
        (
            report_lines(&imported, &root),
            files["subrosa.toml"].clone(),
            root.join("inner/subrosa.toml").exists()
        ),
        (
            vec![
                conversion("SR3003", "Cargo.toml: `patch.other.log`"),
                conversion("SR3004", "Cargo.toml: `replace`"),
                conversion("SR3004", "Cargo.toml: git patch `log`"),
                conversion("SR3004", "Cargo.toml: the dependency of `a` on itself, with `full`"),
                (
                    "SR6013",
                    "the `[patch]` entry `log` matches nothing in the resolved graph".to_owned()
                ),
            ],
            format!(
                "{DEPS}\n[patch]\nlog = {{ git = \"https://example.com/log\", branch = \"HEAD\" }}\n{POLICY}\n\
                 [package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\nkeywords = [\"x\"]\npublish = []\n\n\
                 [deps]\ninner = {{ path = \"inner\" }}\n\n[test-deps]\nprobe = {{ path = \"probe\" }}\n\n[features]\nfull = [\"probe/fast\"]\n\n\
                 [crates.\"test:client\"]\npath = \"tests/client.rs\"\nrequires = [\"full\"]\n\n\
                 [crates.\"test:deep\"]\npath = \"tests/deep/describe.rs\"\n\n\
                 [crates.\"example:client\"]\nrequires = [\"full\"]\n\n\
                 [crates.\"bench:deep\"]\npath = \"benches/deep/describe.rs\"\n\n\
                 [lints]\nunsafe_code = \"forbid\"\n"
            ),
            false
        )
    );
}

/// An unreadable Cargo.lock gives SR0012 before the import writes a manifest.
/// The fixture replaces the lock with a directory. Continuing after that read error would publish an incomplete
/// import.
#[test]
fn an_unreadable_cargo_lock_leaves_no_manifest() {
    let root = crate::scratch::Scratch::new("cargo-import").unwrap();
    write_files(&root, &[("Cargo.toml", "[package]\nname = \"app\"\n")]);
    fs::create_dir(root.join("Cargo.lock")).unwrap();
    let unread = import_at(&root).unwrap_err();
    assert_eq!((unread[0].code, root.join("subrosa.toml").exists()), ("SR0012", false));
}

/// Contract: `sr import` writes each publication key of a `Cargo.toml`. A key that
/// the `[workspace]` of subrosa defaults (`homepage`, `keywords`, `categories`) stays a default of the workspace. An
/// inherited `readme` or `license-file` becomes a path from the directory of the member, because native has no default
/// of a path. Each pattern of `include` or `exclude` stays as it is, because both tools read the patterns of
/// `.gitignore`. An `exclude` beside `include`, which Cargo does not read, is SR3004. `authors` is SR3002: crates.io
/// shows it no more (RFC 3052). `[package.metadata]` stays as TOML. Catches metadata that the import drops, an inherited
/// path that keeps its start at the root, and a pattern that the import drops or writes in another form. Oracle:
/// the packaging rules and the `InheritableFields` of Cargo 3960fa69b, which read an inherited path from the root of the
/// workspace, applied by hand to the fixture.
#[test]
fn the_publication_keys_import() {
    let root = crate::scratch::Scratch::new("import-publication").unwrap();
    for (path, text) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\"]\nresolver = \"3\"\n\n[workspace.package]\nkeywords = [\"cli\"]\n\
             categories = [\"command-line-utilities\"]\nhomepage = \"https://app.test\"\nlicense-file = \"LICENSE\"\n\
             readme = \"README.md\"\n",
        ),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\nauthors = [\"A\"]\n\
             keywords.workspace = true\ncategories.workspace = true\nhomepage.workspace = true\n\
             documentation = \"https://docs.rs/app\"\nreadme.workspace = true\nlicense-file.workspace = true\n\
             include = [\"src/**\", \"**/*.png\", \"/build.rs\", \"assets/\", \"src/**/gen.rs\", \"!keep.rs\"]\n\
             exclude = [\"assets/\"]\n\n\
             [package.metadata.docs.rs]\nall-features = true\nrustdoc-args = [\"--cfg\", \"docsrs\"]\n",
        ),
        ("app/src/main.rs", ""),
        ("LICENSE", ""),
        ("README.md", ""),
    ] {
        fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        fs::write(root.join(path), text).unwrap();
    }
    let imported = Runtime::new().unwrap().run(async |runtime| {
        let set = [("index".to_owned(), String::new()), ("dist".to_owned(), String::new())];
        super::import(runtime, &root, &Default::default(), &set).await.unwrap()
    });
    let lines: Vec<(&str, String)> = (report(&imported, &root).into_iter())
        .map(|line| (line.code, line.message.clone()))
        .collect();
    let line = |code, what: &str| (code, format!("app/Cargo.toml: {what} is not imported as written"));
    let read = |path: &str| fs::read_to_string(root.join(path)).unwrap();
    assert_eq!(
        (lines, read("subrosa.toml"), read("app/subrosa.toml")),
        (
            vec![
                line("SR3002", "`package.authors`"),
                (
                    "SR3004",
                    "Cargo.toml: `workspace.resolver` is not imported as written".to_owned()
                ),
                line("SR3004", "`package.exclude`"),
            ],
            format!(
                "[workspace]\nmembers = [\"app\"]\nhomepage = \"https://app.test\"\nkeywords = [\"cli\"]\n\
                 categories = [\"command-line-utilities\"]\n{DEPS}{POLICY}"
            ),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\ndocumentation = \"https://docs.rs/app\"\n\
             include = [\"src/**\", \"**/*.png\", \"/build.rs\", \"assets/\", \"src/**/gen.rs\", \"!keep.rs\"]\n\
             readme = \"../README.md\"\nlicense-file = \"../LICENSE\"\npublish = []\n\n\
             [package.metadata.docs.rs]\nall-features = true\nrustdoc-args = [\"--cfg\", \"docsrs\"]\n"
                .to_owned()
        )
    );
}

/// Contract: an import stops with SR3002 and writes no manifest when it cannot keep the files of an archive: for a
/// malformed pattern, and for an `include` whose patterns match no path. A native package with no `include` publishes
/// each file of the commit. A pattern of `exclude` that matches no path is one SR3002 line. Catches an import that passes
/// with a shorter list, so a private file goes to crates.io. Oracle: by hand. `cargo package` refuses the first
/// one, and packs no source for the second one.
#[test]
fn an_import_stops_for_a_file_list_that_it_cannot_keep() {
    let import = |key: &str| {
        let root = crate::scratch::Scratch::new("import-list").unwrap();
        let manifest = format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{key}\n");
        write_files(&root, &[("Cargo.toml", &*manifest), ("src/lib.rs", "")]);
        let lines = match import_at(&root) {
            Ok(imported) => report_lines(&imported, &root),
            Err(errors) => (errors.iter())
                .map(|error| (error.code, error.message.clone()))
                .collect(),
        };
        let lines: Vec<String> = (lines.into_iter())
            .filter(|(code, _)| *code == "SR3002")
            .map(|(_, message)| message)
            .collect();
        (lines, root.join("subrosa.toml").exists())
    };
    let malformed = "Cargo.toml: the pattern `/data/[ab` of `package.include` is malformed: a `[` has no `]`, or names no \
                     class of characters";
    assert_eq!(
        import("include = [\"/src\", \"/data/[ab\"]"),
        (vec![malformed.to_owned()], false)
    );
    let unmatched = "Cargo.toml: the pattern `./src` of `package.include` is not imported as written";
    let empty = "Cargo.toml: no pattern of `package.include` matches a path";
    let stopped = import("include = [\"./src\"]");
    assert_eq!(stopped, (vec![empty.to_owned(), unmatched.to_owned()], false));
    let kept = unmatched.replace("include", "exclude").replace("./src", "./big");
    assert_eq!(import("exclude = [\"./big\", \"/data\"]"), (vec![kept], true));
}

/// Contract: each entry of one registry dependency keeps its own requirement, as Cargo holds one requirement for each
/// table. The native entry is an array with one table for each Cargo entry, and the report names no change. Catches
/// the SR1003 that failed the import of parking_lot_core 0.10.0, ring 0.17.14, and rustls-platform-verifier 0.7.1
/// (compat, 2026-12-02), and the SR3017 that stopped the import of `ahash` 0.8.15, whose `getrandom` entries name two
/// ranges (2026-12-03). Oracle: the `libc` entries of parking_lot_core 0.10.0, cut down, with the second range of
/// `ahash`, and the manifest reference of Cargo: a platform table holds its own requirement.
#[test]
fn each_entry_of_a_dependency_keeps_its_requirement() {
    let root = crate::scratch::Scratch::new("import-requirements").unwrap();
    let manifest = "[package]\nname = \"plc\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n\
                    [target.'cfg(unix)'.dependencies]\nlibc = \"0.2.191\"\n\n\
                    [target.'cfg(target_os = \"aix\")'.dependencies]\nlibc = { version = \"0.3\", features = [\"std\"] }\n\n\
                    [build-dependencies]\ncc = \"1.2\"\n\n[target.'cfg(windows)'.build-dependencies]\ncc = \"1.2.30\"\n";
    write_files(&root, &[("Cargo.toml", manifest), ("src/lib.rs", "")]);
    let (imported, files) = proposed(&root);
    let lines: Vec<(&str, String)> = (report(&imported, &root).into_iter())
        .filter(|line| line.code != "SR6006")
        .map(|line| (line.code, line.message.clone()))
        .collect();
    let native = &files["subrosa.toml"];
    fs::remove_dir_all(&root).unwrap_or_default();
    assert_eq!(lines, []);
    let libc = "[deps]\nlibc = [{ version = \"0.2.191\", when = \"cfg(unix)\" }, \
                { version = \"0.3\", features = [\"std\"], when = \"cfg(target_os = \\\"aix\\\")\" }]\n";
    let cc = "[build-deps]\ncc = [{ version = \"1.2\" }, { version = \"1.2.30\", when = \"cfg(windows)\" }]\n";
    assert!(native.contains(libc) && native.contains(cc), "{native}");
}

/// Contract: `sr import` maps the offline keys of `.cargo/config.toml`. Crates.io
/// replacements ending in `directory` or `local-registry` become root `[vendor] dir` (SR3004). Meaning changes
/// because `sr vendor` writes the native layout there. A vendored directory outside the root has no native home
/// (SR3002). `net.offline` is machine policy, so the report gives the exact line of the machine key `offline`
/// (SR3006). Catches a vendored source with no `[vendor]`, a directory that leaves the root written, and
/// `net.offline` dropped or written into the project. Oracle: `SourceConfigMap::load` of Cargo
/// 3960fa69b, which reads `directory` relative to the parent of `.cargo/`.
#[test]
fn the_offline_keys_of_cargo_import() {
    let root = crate::scratch::Scratch::new("import-offline").unwrap();
    let import = |dir: &str| {
        fs::create_dir_all(root.join(".cargo")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(root.join("src/main.rs"), "").unwrap();
        fs::write(root.join("Cargo.lock"), "").unwrap();
        fs::remove_file(root.join("subrosa.toml")).unwrap_or_default();
        let config = format!(
            "[net]\noffline = true\n\n[source.crates-io]\nreplace-with = \"vendored-sources\"\n\n\
             [source.vendored-sources]\ndirectory = \"{dir}\"\n"
        );
        fs::write(root.join(".cargo/config.toml"), config).unwrap();
        let imported = Runtime::new().unwrap().run(async |runtime| {
            super::import(
                runtime,
                &root,
                &Default::default(),
                &[("index".to_owned(), String::new()), ("dist".to_owned(), String::new())],
            )
            .await
        });
        let lines = (imported.unwrap().report.iter())
            .filter(|line| line.message.starts_with(".cargo/config.toml"))
            .map(|line| (line.code, line.message.clone(), line.notes.clone()))
            .collect::<Vec<_>>();
        (lines, fs::read_to_string(root.join("subrosa.toml")).unwrap())
    };
    let line = |code, what: &str, note: &str| {
        let message = format!(".cargo/config.toml: `{what}` is not imported as written");
        (code, message, vec![note.to_owned()])
    };
    let offline = line(
        "SR3006",
        "net.offline",
        "it is machine policy, which no project sets: add `offline = \"true\"` to the machine config file",
    );
    let (lines, manifest) = import("third_party/rust");
    assert_eq!(
        (lines, manifest),
        (
            vec![
                offline.clone(),
                line(
                    "SR3004",
                    "source.crates-io.replace-with",
                    "it becomes the root `[vendor] dir = \"third_party/rust\"`: run `sr vendor` once to write the \
                     sources of the lock there in the layout of subrosa"
                ),
            ],
            format!(
                "{DEPS}\n[vendor]\ndir = \"third_party/rust\"\n{POLICY}\n[package]\nname = \"a\"\nversion = \"0.1.0\"\n\
                 edition = \"2015\"\npublish = true\n"
            )
        )
    );
    let (lines, manifest) = import("../vendor");
    assert_eq!(
        (lines, manifest.contains("[vendor]")),
        (
            vec![
                line(
                    "SR3002",
                    "source.crates-io.replace-with",
                    "the root `[vendor] dir` names a directory below the root"
                ),
                offline,
            ],
            false
        )
    );
}

/// Contract: `sr import` reads the toolchain file and the Cargo configuration of the
/// root as rustup and Cargo read them. When both forms of a file exist, each tool reads the form without `.toml`, and
/// the report names the other one. A one-line `rust-toolchain` names a channel, and one of more lines is TOML. Invalid
/// UTF-8 reports SR1001 with the file and first invalid-byte offset. Invalid TOML reports SR1001 with the parser span.
/// Each error writes nothing. Catches `.toml` preferred over extensionless files, unreported duplicate forms, invalid
/// UTF-8 replaced with U+FFFD, and broken rust-toolchain.toml treated as a channel. Catches a `rust-toolchain` of TOML
/// read as a channel. Oracle: Cargo and rustup references prefer extensionless files when both forms exist. TOML 1.0
/// rejects duplicate keys. Offsets are counted by hand. The rustup book reads a one-line legacy file as a channel. The
/// export leaves out `[registries]`, which Cargo reads from `.cargo/config.toml` (SR3012).
#[test]
fn the_import_reads_each_configuration_file_as_its_tool_reads_it() {
    let root = crate::scratch::Scratch::new("import-forms").unwrap();
    fs::create_dir_all(root.join(".cargo")).unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    let files = [
        (
            "Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n",
        ),
        ("src/main.rs", ""),
        ("Cargo.lock", ""),
        ("rust-toolchain", "1.89.0\n"),
        ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.90.0\"\n"),
        (
            ".cargo/config",
            "[registries.corp]\nindex = \"sparse+https://plain.example/index/\"\n",
        ),
        (
            ".cargo/config.toml",
            "[registries.corp]\nindex = \"sparse+https://toml.example/index/\"\n",
        ),
    ];
    let team = || {
        for (path, text) in files {
            fs::write(root.join(path), text).unwrap();
        }
    };
    team();
    let import = || {
        fs::remove_file(root.join("subrosa.toml")).unwrap_or_default();
        Runtime::new().unwrap().run(async |runtime| {
            super::import(
                runtime,
                &root,
                &Default::default(),
                &[("index".to_owned(), String::new()), ("dist".to_owned(), String::new())],
            )
            .await
        })
    };
    let imported = import().unwrap();
    let lines: Vec<(&str, &str, &[String])> = (report(&imported, &root).into_iter())
        .map(|line| (line.code, &*line.message, &line.notes[..]))
        .collect();
    let note = |tool: &str, plain: &str| {
        vec![format!(
            "{tool} reads only `{plain}` when both exist, and so does the import"
        )]
    };
    assert_eq!(
        (lines, fs::read_to_string(root.join("subrosa.toml")).unwrap()),
        (
            vec![
                (
                    "SR3002",
                    "`.cargo/config.toml` is not imported",
                    &note("Cargo", "config")[..]
                ),
                (
                    "SR3002",
                    "`rust-toolchain.toml` is not imported",
                    &note("rustup", "rust-toolchain")[..]
                ),
                (
                    "SR3012",
                    "`subrosa.toml`: the export leaves out `[registries]`",
                    &["Cargo reads it from `.cargo/config.toml`, which the export does not write".to_owned()][..]
                ),
            ],
            format!(
                "{DEPS}\n[toolchain]\nchannel = \"1.89.0\"\n\n[registries]\ncorp = {{ index = \"sparse+https://plain.example/index/\" }}\n{POLICY}\n\
                 [package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = []\n"
            )
        )
    );
    // The import wrote the export over `Cargo.toml`, `Cargo.lock`, and `rust-toolchain.toml`, and removed
    // `rust-toolchain`, so each later import starts from the files of the team.
    team();
    // The byte 0xff starts no UTF-8 sequence: 8 bytes of `[build]\n` and 8 of `jobs = "` come before it.
    fs::remove_file(root.join(".cargo/config")).unwrap();
    fs::write(root.join(".cargo/config.toml"), b"[build]\njobs = \"\xff\"\n").unwrap();
    let errors = import().unwrap_err();
    assert_eq!(
        (errors[0].code, &*errors[0].message, root.join("subrosa.toml").exists()),
        (
            "SR1001",
            "cannot read `.cargo/config.toml`: invalid utf-8 sequence of 1 bytes from index 16",
            false
        )
    );
    // The first `channel` key starts after the 12 bytes of `[toolchain]\n`, and the second after the 19 of the first
    // entry. The error labels the second, then the first.
    fs::remove_file(root.join(".cargo/config.toml")).unwrap();
    fs::remove_file(root.join("rust-toolchain")).unwrap();
    let twice = "[toolchain]\nchannel = \"1.90.0\"\nchannel = \"1.91.0\"\n";
    fs::write(root.join("rust-toolchain.toml"), twice).unwrap();
    let errors = import().unwrap_err();
    let spans: Vec<_> = (errors[0].labels.iter())
        .map(|label| (label.span.start, label.span.end))
        .collect();
    assert_eq!(
        (
            errors[0].code,
            &*errors[0].message,
            spans,
            root.join("subrosa.toml").exists()
        ),
        (
            "SR1001",
            "`rust-toolchain.toml` is not valid TOML: duplicate key",
            vec![(31, 38), (12, 19)],
            false
        )
    );
    // A `rust-toolchain` of more than one line is TOML.
    fs::remove_file(root.join("rust-toolchain.toml")).unwrap();
    fs::write(root.join("rust-toolchain"), "[toolchain]\nchannel = \"1.87.0\"\n").unwrap();
    let imported = import().unwrap();
    assert_eq!(
        (
            report(&imported, &root).len(),
            fs::read_to_string(root.join("subrosa.toml")).unwrap()
        ),
        (
            0,
            format!(
                "{DEPS}\n[toolchain]\nchannel = \"1.87.0\"\n{POLICY}\n[package]\nname = \"a\"\nversion = \"0.1.0\"\n\
                 edition = \"2021\"\npublish = []\n"
            )
        )
    );
}

/// Contract: import reports each effective root-build setting once, from Cargo's
/// selected source. Variables override files. Deeper files override ancestors. `$CARGO_HOME` has lowest precedence.
/// Files outside the root supply machine configuration and are not imported. `$CARGO_HOME` registries receive root
/// `[registries]` reports. Their credential providers receive machine-config reports (SR3006). A key of a file takes
/// the line of its variable: `build.rustc-wrapper` that of `RUSTC_WRAPPER`. The file of a member, and a `rustup
/// override` of a member, apply only when Cargo runs inside that member. With no toolchain file at the root, rustup
/// takes the first one above it. `RUSTFLAGS` gets the typed home of each flag. Cargo files above the scratch
/// root represent host configuration, such as `%USERPROFILE%/.cargo` above `%TEMP%`. Tests exclude those external
/// lines through [`inherited::foreign`]. Each key outside the root takes the line of its row: a token, `rustc`, a
/// publish age, a vendored source, and a replacement that ends at a registry over git are SR3002. A registry outside
/// the root that the project does not use, `legacy`, gives no line: it changes no build of the project. `corp` is used,
/// because it replaces crates.io, and `mirror`, because `a` publishes to it.
/// A replacement that ends at a registry of `[registries]`, and `CARGO_NET_OFFLINE`, are SR3006. The index and the
/// credential provider of `registries.crates-io` have no native home: Cargo reads crates.io from `[registry]`. A token
/// variable is SR3002. `RUSTUP_TOOLCHAIN` is SR3002 and goes over each override and toolchain file, also of a member.
/// The home of rustup defaults to `.rustup` in the home of the user. A `build.rustflags` of the root becomes
/// `[target."cfg(all())"]`, whatever the variables of the import, and its `--cfg` is the legacy form (SR3010).
/// `build.jobs` is machine policy (SR3006), and `CARGO_HOME` is SR3008: the store of subrosa holds each download.
/// The export leaves out `[target]`, which Cargo reads from `.cargo/config.toml` (SR3012).
/// Catches unread ancestor or `$CARGO_HOME` files, machine registries written into projects, a line of a registry that
/// the project does not use, and settings reported twice or from incorrect sources. Catches differing file/variable reports and member files treated as root config.
/// Also catches unreported ancestor toolchains or overrides and dropped variables. Catches filters retaining host lines
/// or omitting fixture lines. Catches each key or variable that takes the line of another row, and a home of rustup
/// that the home of the user does not give. Oracle: Cargo's configuration reference gives deeper files precedence,
/// then ancestors, with home files last. Environment variables override TOML, and root builds ignore workspace-member
/// config files. rustup discovers both override forms by walking toward the filesystem root. Also uses
/// the dispositions of the Cargo manifest rules, the flag locations of the lowering, and the Cargo table.
#[test]
fn the_import_reports_each_setting_that_a_build_of_cargo_inherits() {
    let host = crate::scratch::Scratch::new("import-inherited").unwrap();
    let dir = host.join("fixture");
    fs::remove_dir_all(&host).unwrap_or_default();
    fs::create_dir_all(host.join(".cargo")).unwrap();
    fs::write(host.join(".cargo/config.toml"), "[net]\nretry = 3\n").unwrap();
    let settings = format!("[overrides]\n'{}' = \"nightly\"\n", dir.join("ws/a").display());
    let machine = "[registry]\ntoken = \"t\"\nglobal-min-publish-age = \"3 days\"\n\n\
                   [registries.corp]\nindex = \"sparse+https://corp.example/index/\"\n\
                   credential-provider = \"cargo:token-from-stdout corp-token\"\ntoken = \"t\"\n\n\
                   [registries.crates-io]\nindex = \"sparse+https://index.crates.io/\"\ncredential-provider = \"cargo:token\"\n\n\
                   [registries.legacy]\nindex = \"https://git.example/index\"\n\n\
                   [registries.mirror]\nindex = \"sparse+https://mirror.example/index/\"\n\n\
                   [source.crates-io]\nreplace-with = \"corp\"\n\n\
                   [source.corp-src]\nregistry = \"sparse+https://corp.example/index/\"\nreplace-with = \"corp-git\"\n\n\
                   [source.corp-git]\nregistry = \"https://git.example/other\"\n\n\
                   [source.corp-vendor]\nregistry = \"sparse+https://corp.example/index\"\nreplace-with = \"vendored\"\n\n\
                   [source.vendored]\ndirectory = \"vendor\"\n\n\
                   [build]\njobs = 8\nrustc-wrapper = \"sccache\"\nrustc = \"/opt/rustc\"\n";
    let files = [
        ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.88.0\"\n"),
        ("user/.rustup/settings.toml", &settings),
        ("home/config.toml", machine),
        (".cargo/config.toml", "[build]\njobs = 4\n"),
        ("ws/Cargo.toml", "[workspace]\nmembers = [\"a\"]\nresolver = \"2\"\n"),
        ("ws/.cargo/config.toml", "[build]\nrustflags = [\"--cfg\", \"slow\"]\n"),
        (
            "ws/a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = [\"mirror\"]\nlicense = \"MIT\"\ndescription = \"a\"\n",
        ),
        ("ws/a/src/lib.rs", ""),
        ("ws/a/.cargo/config.toml", "[build]\njobs = 1\n"),
        ("ws/a/rust-toolchain.toml", "[toolchain]\nchannel = \"beta\"\n"),
        ("ws/Cargo.lock", ""),
    ];
    // The report of an import with the variables `vars`, with each home of the user at `user/`. An import writes the
    // export over the Cargo files, so each one starts from the files of the fixture.
    let import = |vars: &[(&str, &str)]| {
        write_files(&dir, &files);
        for file in ["subrosa.toml", "subrosa.lock"] {
            fs::remove_file(dir.join("ws").join(file)).unwrap_or_default();
        }
        let mut env = crate::engine::inputs::Variables::default();
        let user = dir.join("user").display().to_string();
        let home = dir.join("home").display().to_string();
        for (name, value) in [("CARGO_HOME", &*home), ("HOME", &user), ("USERPROFILE", &user)]
            .iter()
            .chain(vars)
        {
            env.vars.insert((*name).to_owned(), (*value).to_owned());
        }
        let imported = Runtime::new().unwrap().run(async |runtime| {
            let set = [("index".to_owned(), String::new()), ("dist".to_owned(), String::new())];
            super::import(runtime, &dir.join("ws"), &env, &set).await.unwrap()
        });
        let lines: Vec<(&str, String, Vec<String>)> = (report(&imported, &dir).into_iter())
            .map(|line| (line.code, line.message.clone(), line.notes.clone()))
            .collect();
        (lines, fs::read_to_string(dir.join("ws/subrosa.toml")).unwrap())
    };
    // A path of the host joins each component, so Windows shows `\` as the import does.
    let shown = |path: &str| {
        (path.split('/').fold(dir.clone(), |at, part| at.join(part)))
            .display()
            .to_string()
    };
    let (above, home) = (shown(".cargo/config.toml"), shown("home/config.toml"));
    let line = |code: &'static str, file: &str, what: &str, note: &str| {
        (
            code,
            format!("{file}: `{what}` is not imported as written"),
            vec![note.to_owned()],
        )
    };
    let add =
        |line: &str| format!("it is machine policy, which no project sets: add `{line}` to the machine config file");
    let token = "subrosa reads a token only from a credential provider, never as plain text";
    let (none, git) = (
        "it has no native home",
        "subrosa reads an index only over the sparse protocol",
    );
    // The lines of the Cargo home by class, then by key.
    let homes = [
        line(
            "SR3002",
            &home,
            "build.rustc",
            "subrosa runs the toolchain that `subrosa.lock` records, or a local one of the machine key `toolchains.<name>`",
        ),
        line(
            "SR3002",
            &home,
            "registries.corp.index",
            "subrosa names each registry in the project: add `corp = { index = \"sparse+https://corp.example/index/\" }` to \
             the root `[registries]`",
        ),
        line("SR3002", &home, "registries.corp.token", token),
        line("SR3002", &home, "registries.crates-io.credential-provider", none),
        line("SR3002", &home, "registries.crates-io.index", none),
        line(
            "SR3002",
            &home,
            "registries.mirror.index",
            "subrosa names each registry in the project: add `mirror = { index = \"sparse+https://mirror.example/index/\" }` \
             to the root `[registries]`",
        ),
        line(
            "SR3002",
            &home,
            "registry.global-min-publish-age",
            "subrosa takes the publish age only from the root `[policy]`",
        ),
        line("SR3002", &home, "registry.token", token),
        line("SR3002", &home, "source.corp-src.replace-with", git),
        line(
            "SR3002",
            &home,
            "source.corp-vendor.replace-with",
            "subrosa reads a vendored source only from the root `[vendor] dir`",
        ),
    ];
    let machine = [
        line(
            "SR3006",
            &home,
            "registries.corp.credential-provider",
            &add("registries.corp.credential-provider = \"cargo:token-from-stdout corp-token\""),
        ),
        line(
            "SR3006",
            &home,
            "source.crates-io.replace-with",
            &add("index = \"sparse+https://corp.example/index/\""),
        ),
    ];
    let wrapper = line(
        "SR3008",
        &home,
        "build.rustc-wrapper",
        "subrosa runs no wrapper of rustc: it keys and reuses each compile itself",
    );
    let jobs = line("SR3006", &above, "build.jobs", &add("jobs = \"4\""));
    let member = (
        "SR3002",
        "`a/.cargo/config.toml` is not imported".to_owned(),
        vec!["Cargo reads it only when it runs inside `a`".to_owned()],
    );
    let resolver = line(
        "SR3004",
        "Cargo.toml",
        "workspace.resolver",
        "native feature unification replaces the resolver of Cargo",
    );
    let variable = |code: &'static str, name: &str, notes: &[String]| {
        (
            code,
            format!("the environment: `{name}` is not imported as written"),
            notes.to_vec(),
        )
    };
    let home = variable(
        "SR3008",
        "CARGO_HOME",
        &[
            "subrosa reads sparse crates.io archives from this directory and keeps each verified package in its store"
                .to_owned(),
        ],
    );
    let slow = (
        "SR3010",
        ".cargo/config.toml: `--cfg slow` of `build.rustflags` is not imported as written".to_owned(),
        vec![
            "write `x = { cfg = [\"slow\"] }` on the entry of each package `x` that reads the cfg: only those crates and \
             their dependents compile with it, so each other crate shares its result with each project of the machine"
                .to_owned(),
            "subrosa removes the legacy form `--cfg <name>` in `[target.\"<platform>\"] rustflags` one year after v1"
                .to_owned(),
        ],
    );
    // The export leaves out `[target]`, which Cargo reads from `.cargo/config.toml`.
    let target = (
        "SR3012",
        "`subrosa.toml`: the export leaves out `[target]`".to_owned(),
        vec!["Cargo reads it from `.cargo/config.toml`, which the export does not write".to_owned()],
    );
    let (lines, written) = import(&[
        ("RUSTFLAGS", "--cfg fast -C opt-level=3"),
        ("CARGO_NET_OFFLINE", "true"),
        ("CARGO_REGISTRIES_OTHER_TOKEN", "t"),
    ]);
    // By class, then by file: each file of the fixture outside the root by its absolute path, then `Cargo.toml`, the
    // file of the member, and the environment.
    let expected: Vec<_> = (homes.iter().cloned())
        .chain([
            (
                "SR3002",
                format!("`{}` is not imported", shown("rust-toolchain.toml")),
                vec![format!(
                    "rustup reads it in each directory below `{}`, and subrosa takes the toolchain only from the root \
                     `[toolchain]`",
                    dir.display()
                )],
            ),
            (
                "SR3002",
                format!(
                    "{}: the override of `a` is not imported as written",
                    shown("user/.rustup/settings.toml")
                ),
                vec![
                    "rustup takes it only when Cargo runs inside `a`. A lock domain can name the compiler of its members: \
                     `[domains.<name>] toolchain`"
                        .to_owned(),
                ],
            ),
            member.clone(),
            variable("SR3002", "CARGO_REGISTRIES_OTHER_TOKEN", &[token.to_owned()]),
            variable(
                "SR3002",
                "RUSTFLAGS",
                &[
                    "subrosa does not read it, and a build stops when it asks for a check (SR4037): put each flag in the \
                     `rustflags` of a profile"
                        .to_owned(),
                    "the home of `--cfg` is the `cfg` of a profile or of a dependency".to_owned(),
                    "the home of `-C opt-level` is the profile key `opt-level`".to_owned(),
                ],
            ),
        ])
        .chain([target.clone(), slow.clone(), jobs.clone()])
        .chain(machine.clone())
        .chain([
            variable("SR3006", "CARGO_NET_OFFLINE", &[add("offline = \"true\"")]),
            wrapper.clone(),
            resolver.clone(),
            home.clone(),
        ])
        .collect();
    let table = "\n[target.\"cfg(all())\"]\nrustflags = [\"--cfg\", \"slow\"]\n";
    assert_eq!(
        (lines, written),
        (
            expected,
            format!("[workspace]\nmembers = [\"a\"]\n{DEPS}{table}{POLICY}")
        )
    );
    // `RUSTUP_TOOLCHAIN` goes over each override and each toolchain file, also of a member.
    let (lines, _) = import(&[("RUSTUP_TOOLCHAIN", "nightly")]);
    let pinned = "subrosa takes the toolchain only from the root `[toolchain]` and from `subrosa.lock`";
    let expected: Vec<_> = (homes.into_iter())
        .chain([
            member,
            variable("SR3002", "RUSTUP_TOOLCHAIN", &[pinned.to_owned()]),
            target,
            slow,
            jobs,
        ])
        .chain(machine)
        .chain([wrapper, resolver, home])
        .collect();
    assert_eq!(lines, expected);
}

/// Contract: where the native formatter refuses a key that the rustfmt of the project reads, the import selects rustfmt
/// in the root manifest. The reason is there and in one line at a boundary (SR8202). Each other project gets no
/// `[format]`, also one with a stable toolchain, because its rustfmt ignores the key. Catches an import after which
/// `sr fmt` stops, and a project that keeps rustfmt with no cause. Oracle: rustfmt 1.12.0, which reads `indent_style`
/// and `imports_granularity` only on nightly, and the native manifest by hand.
#[test]
fn the_import_keeps_rustfmt_for_a_refused_setting() {
    for (channel, config, kept) in [
        ("nightly-2026-12-05", "indent_style = \"Visual\"\n", true),
        ("nightly-2026-12-05", "imports_granularity = \"Crate\"\n", false),
        ("1.90.0", "indent_style = \"Visual\"\n", false),
    ] {
        let root = crate::scratch::Scratch::new("import-format").unwrap();
        let package = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
        write_files(
            &root,
            &[
                ("Cargo.toml", "[workspace]\nmembers = [\"app\"]\n"),
                (
                    "rust-toolchain.toml",
                    &format!("[toolchain]\nchannel = \"{channel}\"\n"),
                ),
                ("app/Cargo.toml", package),
                ("app/src/main.rs", "fn main() {}\n"),
                ("app/rustfmt.toml", config),
            ],
        );
        let (imported, files) = proposed(&root);
        let mut lines = report_lines(&imported, &root);
        lines.retain(|(code, _)| code.starts_with("SR82"));
        let reason = "`indent_style` in `app/rustfmt.toml` must be `\"Block\"` for the native formatter".to_owned();
        let table = format!("\n[format]\n# {reason} (SR8202).\nengine = \"rustfmt\"\n");
        let native = &files["subrosa.toml"];
        assert_eq!(
            (native.contains("[format]"), native.ends_with(&table)),
            (kept, kept),
            "{channel} {config}: {native}"
        );
        assert_eq!(
            lines,
            Vec::from_iter(kept.then_some(("SR8202", reason))),
            "{channel} {config}"
        );
    }
}

/// Contract: each line of the import report has the class of its
/// code, and the report gives its lines by class: unsupported, at a boundary, native facilities, then defects. In a
/// class, the lines go by file, then by key. A line of no class keeps its place after them: the lock of `log` needs the
/// index, which the test does not give (SR6006). `build.rustc-wrapper` and `build.target-dir` are SR3008: subrosa needs no
/// key for them. Each tool of the project that builds through Cargo or reads its files is SR3011: trunk, Dependabot
/// for a `dependabot.yml` that names `cargo`, each table of the configuration of Cargo-Rail, and cargo-leptos for its
/// table of `[package.metadata]`, in place of SR3002. So is a test dependency on trybuild, by its package: here under
/// the name `tb`. A normal dependency on `cargo_metadata` gives no line: a tool can run Cargo as its product. A
/// `pyproject.toml` whose backend is not maturin gives no line. A `rustfmt.toml` of a member gives no line, because `sr
/// fmt` reads it as `cargo fmt` does, and one above the root is SR1020. A `clippy.toml` of a member gives
/// no line, because `sr check` reads it as `cargo clippy` does. A note says what subrosa does,
/// and a help says what the team does, with no part of the plan of subrosa. The Dependabot finding names the scheduled native update. Catches lines in the order of their codes or of
/// the files that the import reads, and the two keys reported as SR3002. Also catches a tool of the census that the
/// import does not find, a test dependency found by its name and not by its package, a driver of Cargo found in each
/// class of dependency, a `pyproject.toml` named with no check of its backend, a SR3003 line with no help, and the
/// SR3002 line for the `clippy.toml` or the `rustfmt.toml` of a member, which `sr check` and `sr fmt` read. Oracle:
/// the tables of classes, keys, and tools of the import report, and the Cargo table for `build.jobs` (SR3006) and
/// `build.rustdocflags` (SR3003), applied by hand to the fixture.
#[test]
fn the_import_report_gives_each_line_its_class() {
    let dir = crate::scratch::Scratch::new("import-classes").unwrap();
    let root = dir.join("ws");
    fs::remove_dir_all(&dir).unwrap_or_default();
    fs::create_dir_all(&root).unwrap();
    fs::write(dir.join("rustfmt.toml"), "max_width = 100\n").unwrap();
    for (path, text) in [
        ("Cargo.toml", "[workspace]\nmembers = [\"app\"]\n"),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n\
             [dependencies]\nlog = \"0.4\"\ncargo_metadata = \"0.18\"\n\n\
             [dev-dependencies]\ntb = { package = \"trybuild\", version = \"1\" }\n\n\
             [package.metadata.leptos]\nsite-root = \"site\"\n",
        ),
        ("app/src/main.rs", ""),
        ("app/rustfmt.toml", "max_width = 100\n"),
        ("app/clippy.toml", "disallowed-names = [\"bar\"]\n"),
        (
            ".cargo/config.toml",
            "[build]\nrustc-wrapper = \"sccache\"\ntarget-dir = \"out\"\njobs = 2\nrustdocflags = \"--cfg docsrs\"\n\n\
             [net]\noffline = true\n",
        ),
        ("Trunk.toml", "[build]\ntarget = \"index.html\"\n"),
        (
            ".github/dependabot.yml",
            "version: 2\nupdates:\n  - package-ecosystem: \"cargo\"\n    directory: \"/\"\n",
        ),
        (".config/rail.toml", "[unify]\nmode = \"strict\"\n"),
        (
            "pyproject.toml",
            "[build-system]\nrequires = [\"setuptools\"]\nbuild-backend = \"setuptools.build_meta\"\n",
        ),
    ] {
        fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        fs::write(root.join(path), text).unwrap();
    }
    let imported = Runtime::new().unwrap().run(async |runtime| {
        let set = [("index".to_owned(), String::new()), ("dist".to_owned(), String::new())];
        super::import(runtime, &root, &Default::default(), &set).await.unwrap()
    });
    // The test owns the directory above the root, so its `rustfmt.toml` is no line of the host.
    let lines: Vec<(&str, &str)> = (report(&imported, &dir).into_iter())
        .map(|line| (line.code, line.message.as_str()))
        .collect();
    let tool = "a tool outside subrosa";
    let above = format!(
        "`{}` configures rustfmt above the root",
        dir.join("rustfmt.toml").display()
    );
    assert_eq!(
        lines,
        [
            (
                "SR3003",
                ".cargo/config.toml: `build.rustdocflags` is not imported as written"
            ),
            ("SR1020", above.as_str()),
            ("SR3006", ".cargo/config.toml: `build.jobs` is not imported as written"),
            ("SR3006", ".cargo/config.toml: `net.offline` is not imported as written"),
            (
                "SR3011",
                &format!(".config/rail.toml: `unify` configures Cargo-Rail, {tool}")
            ),
            (
                "SR3011",
                &format!("`.github/dependabot.yml` configures Dependabot, {tool}")
            ),
            ("SR3011", &format!("`Trunk.toml` configures trunk, {tool}")),
            (
                "SR3011",
                "app/Cargo.toml: a test runs Cargo through `dev-dependencies.tb`"
            ),
            (
                "SR3011",
                &format!("app/Cargo.toml: `package.metadata.leptos` configures cargo-leptos, {tool}"),
            ),
            (
                "SR3008",
                ".cargo/config.toml: `build.rustc-wrapper` is not imported as written"
            ),
            (
                "SR3008",
                ".cargo/config.toml: `build.target-dir` is not imported as written"
            ),
            (
                "SR3004",
                "Cargo.toml: the default `resolver = \"1\"` is not imported as written"
            ),
            (
                "SR6006",
                "the metadata of the registry `crates-io` is not available on this machine"
            ),
        ]
    );
    // A note says what subrosa does, and the help what the team does: for a key that subrosa does not import, for a table
    // of Cargo-Rail, and for trybuild.
    let lines = report(&imported, &dir);
    let said = |index: usize| (&lines[index].notes[..], &lines[index].help[..]);
    let text = |text: &str| vec![text.to_owned()];
    let trybuild = [
        "no source of the member names trybuild, so only a macro of another crate can run trybuild",
        "it builds each case with `cargo --offline`, so each dependency comes from the cache of Cargo",
        "subrosa gives a test the `cargo` of the locked toolchain as `CARGO` and first in `PATH`, which reads the Cargo \
         files",
    ]
    .map(str::to_owned);
    assert_eq!(
        [said(0), said(4), said(5), said(7)],
        [
            (
                &text("`sr doc` passes no flag of a project to rustdoc")[..],
                &text("keep it for `cargo doc`")[..]
            ),
            (
                &text("subrosa has no native home for it")[..],
                &text("keep the Cargo files that it reads while the project uses it")[..]
            ),
            (
                &text("Dependabot alerts can use the submitted native locks")[..],
                &text(
                    "use `sr import --apply-fixes` with a release for a plain root Cargo schedule. For other Cargo entries, follow the CI guide"
                )[..]
            ),
            (
                &trybuild[..],
                &text(
                    "`sr test` runs each test that calls trybuild as `cargo test` does. Run `cargo fetch` once to fill \
                     the cache of Cargo, and keep the Cargo files that trybuild reads. A crate of kind `ui` takes the \
                     place of such a test only with `replaces`"
                )[..]
            ),
        ]
    );
}

/// Contract: `sr import` sends each flag of rustc of the configuration file of the
/// root to the home of its class. From `build.rustflags`, a profile flag becomes the key of each built-in profile and of
/// its `deps` and `host` tables, a lint flag joins the root `[lints]`, also of a lone package, and `--check-cfg` joins the
/// `[cfg]` of each member. The legacy `--cfg` (SR3010) and each other flag stay in `[target."cfg(all())"]`.
/// `target-cpu=native` is SR3003, whose help names a CPU that the machines of the target share, and an option that subrosa
/// sets is SR3008. Each `target.<platform>.rustflags` becomes its `[target]` entry, in the order of Cargo: each target
/// name, then each `cfg(…)` by its text. `build.rustflags` comes first in `cfg(all())`, with a SR3004 line, because Cargo
/// takes it only where no flag of a target holds.
/// A GNU linker option stays with its target. A `target.<platform>.runner` becomes the `runner` of its entry, by its path
/// or by its name in `PATH`. `build-std` of `core` and `alloc` is SR3008, because subrosa builds both.
/// `build.warnings` becomes the level of `warnings` in the root `[lints]`. A lint of `build.rustdocflags` goes there too,
/// with a SR3004 line, because each compile obeys it. When the flags of rustc give the lint another level, the line of the
/// key names it (SR3003).
/// Preserve a cap and a forced warning after ordinary workspace levels. They affect later source directives.
/// The load of each import passes. Catches the `crt-static` entries lost, `-D warnings` kept in `rustflags` (SR1015 at
/// the load), a missing linker flag, the flags of `build.rustflags` after those of `cfg(all())`, a runner lost, and a
/// denied warning of Cargo or rustdoc that passes after the import. Also catches a CPU for the machine of the import on
/// the line of another target.
/// Oracle: by hand from the Cargo table, with the `[target]` tables of ripgrep at e89fff89 and of zed at 76659a55, the
/// corpus revisions.
#[test]
fn committed_rustflags_take_their_typed_homes() {
    let base = crate::scratch::Scratch::new("import-rustflags").unwrap();
    // The lines of `.cargo/config.toml` of an import of `files`, each with its notes and help, and each `subrosa.toml` that
    // `manifests` names. The verification load gives no SR3005.
    let import = |name: &str, files: &[(&str, &str)], manifests: &[&str]| {
        let root = base.join(name);
        for (path, text) in files {
            let path = path.split('/').fold(root.clone(), |path, part| path.join(part));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let set =
            [("index", ""), ("dist", ""), ("offline", "true")].map(|(key, value)| (key.to_owned(), value.to_owned()));
        let imported = Runtime::new()
            .unwrap()
            .run(async |runtime| super::import(runtime, &root, &Default::default(), &set).await)
            .unwrap();
        assert!(
            imported.report.iter().all(|line| line.code != "SR3005"),
            "{:?}",
            imported.report
        );
        let lines: Vec<(&str, String, Vec<String>, Vec<String>)> = (imported.report.iter())
            .filter(|line| line.message.starts_with(".cargo/config.toml: "))
            .map(|line| (line.code, line.message.clone(), line.notes.clone(), line.help.clone()))
            .collect();
        let written: Vec<String> = (manifests.iter())
            .map(|manifest| fs::read_to_string(root.join(manifest)).unwrap())
            .collect();
        (lines, written)
    };
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n")
    };
    let line = |code: &'static str, what: &str, notes: &[&str], help: &[&str]| {
        (
            code,
            format!(".cargo/config.toml: `{what}` is not imported as written"),
            notes.iter().map(|note| (*note).to_owned()).collect::<Vec<_>>(),
            help.iter().map(|help| (*help).to_owned()).collect::<Vec<_>>(),
        )
    };
    let legacy = |name: &str| {
        [
            format!(
                "write `x = {{ cfg = [\"{name}\"] }}` on the entry of each package `x` that reads the cfg: only those \
                 crates and their dependents compile with it, so each other crate shares its result with each project \
                 of the machine"
            ),
            "subrosa removes the legacy form `--cfg <name>` in `[target.\"<platform>\"] rustflags` one year after v1"
                .to_owned(),
        ]
    };
    // The line for a CPU of the target, by hand: the target of the machines of CI, and Linux for a Mac.
    let cpu = |target: &str, cpu: &str, runs: &str| {
        format!(
            "write `rustflags = [\"-C\", \"target-cpu={cpu}\"]` in `[target.{target}]`, or leave it out: {runs} runs \
             that code"
        )
    };
    let (avx2, neoverse) = ("each x86-64 machine with AVX2", "each Arm server with a Neoverse core");
    let linux = cpu("x86_64-unknown-linux-gnu", "x86-64-v3", avx2);
    let host = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        format!("{linux}. A Mac with Apple silicon needs no flag, because rustc compiles for `apple-m1` by default")
    } else if cfg!(windows) {
        cpu("x86_64-pc-windows-msvc", "x86-64-v3", avx2)
    } else if cfg!(target_arch = "aarch64") {
        cpu("aarch64-unknown-linux-gnu", "neoverse-n1", neoverse)
    } else {
        linux.clone()
    };
    // (a) The flags of `build.rustflags` of a workspace.
    let flags = "[build]\nrustflags = [\"-C\", \"force-frame-pointers=yes\", \"-C\", \"debuginfo=0\", \"-D\", \"warnings\", \
                 \"--cfg\", \
                 \"x_unstable\", \"-C\", \"target-cpu=native\", \"-Z\", \"share-generics\", \"--crate-type\", \"lib\", \
                 \"--check-cfg\", \"cfg(x_unstable)\", \"--cap-lints=allow\", \"--force-warn\", \"clippy::cargo\", \
                 '--cfg=x_backend=\"serial\"', '--cfg=target_os=\"none\"', '--check-cfg=cfg(x_backend, values(\"serial\"))']\n";
    let (lines, written) = import(
        "workspace",
        &[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\nresolver = \"2\"\n"),
            ("a/Cargo.toml", &package("a")),
            ("a/src/lib.rs", ""),
            (".cargo/config.toml", flags),
        ],
        &["subrosa.toml", "a/subrosa.toml"],
    );
    let [x_unstable, removal] = legacy("x_unstable");
    let [x_backend, _] = legacy(r#"x_backend=\"serial\""#);
    assert_eq!(
        lines,
        [
            line(
                "SR3002",
                "--cfg=target_os=\"none\"` of `build.rustflags",
                &["only `<name>` and `<name>=\"<value>\"` have a native home, with a name that rustc does not define"],
                &[]
            ),
            line(
                "SR3003",
                "-C target-cpu=native` of `build.rustflags",
                &["it is machine-local, so no project holds it, and subrosa has no machine key for it yet"],
                &[&host],
            ),
            line(
                "SR3010",
                "--cfg x_unstable` of `build.rustflags",
                &[&x_unstable, &removal],
                &[]
            ),
            line(
                "SR3010",
                "--cfg=x_backend=\"serial\"` of `build.rustflags",
                &[&x_backend, &removal],
                &[]
            ),
            line(
                "SR3008",
                "--crate-type lib` of `build.rustflags",
                &["subrosa sets it for each invocation"],
                &[]
            ),
            line(
                "SR3004",
                "-C debuginfo=0` of `build.rustflags",
                &["it becomes `debug = \"none\"` in each built-in profile and in its `deps` and `host` tables"],
                &[],
            ),
            line(
                "SR3004",
                "-C force-frame-pointers=yes` of `build.rustflags",
                &["it becomes `frame-pointers = true` in each built-in profile and in its `deps` and `host` tables"],
                &[],
            ),
        ]
    );
    let profiles: String = ["dev", "release", "dist", "test", "bench", "profiling"]
        .iter()
        .flat_map(|name| {
            [
                format!("[profile.{name}]"),
                format!("[profile.{name}.deps]"),
                format!("[profile.{name}.host]"),
            ]
        })
        .map(|table| {
            // The flag gives the debug information of the dependencies of `dev` and `test`, and Cargo their opt level.
            let cargo = if ["[profile.dev.deps]", "[profile.test.deps]"].contains(&&*table) {
                "opt-level = 0\n"
            } else {
                ""
            };
            format!("\n{table}\n{cargo}frame-pointers = true\ndebug = \"none\"\n")
        })
        .collect();
    let root = format!(
        "[workspace]\nmembers = [\"a\"]\n\n[lints]\nwarnings = \"deny\"\ncap-lints = {{ level = \"allow\", priority = 1 }}\n\n[lints.clippy]\ncargo = {{ level = \"force-warn\", priority = 2 }}\n{profiles}\n[target.\"cfg(all())\"]\n\
         rustflags = [\"--cfg\", \"x_unstable\", \"-Z\", \"share-generics\", \"--cfg=x_backend=\\\"serial\\\"\"]\n{POLICY}"
    );
    let member = "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = []\n\n\
                  [cfg]\nx_unstable = []\nx_backend = [\"serial\"]\n";
    assert_eq!(written, [root, member.to_owned()]);
    // Two tied manifest levels leave no larger integer. Keep the tie and apply both flags in order.
    let (lines, written) = import(
        "ordered",
        &[
            (
                "Cargo.toml",
                &format!(
                    "{}[lints.clippy]\nall = {{ level = 'warn', priority = 9223372036854775807 }}\npedantic = {{ level = 'warn', priority = 9223372036854775807 }}\n",
                    package("ordered")
                ),
            ),
            ("src/lib.rs", ""),
            (
                ".cargo/config.toml",
                "[build]\nrustflags = ['-Wclippy::cargo', '-Aclippy::negative_feature_names']\n",
            ),
        ],
        &["subrosa.toml"],
    );
    assert_eq!(lines, []);
    assert!(
        written[0].contains(
            "[lints.clippy]\nall = { level = \"warn\", priority = 0 }\npedantic = { level = \"warn\", priority = 0 }\n\
         cargo = { level = \"warn\", priority = 1 }\nnegative_feature_names = { level = \"allow\", priority = 2 }\n"
        ),
        "{}",
        written[0]
    );
    // The levels of `build.warnings` and the flags of `build.rustdocflags`, with the native lints of each.
    let both = "it goes to the root `[lints]`, which hold for each compile and for each page";
    let gone = "`sr doc` passes no flag of a project to rustdoc";
    let denied = line("SR3004", "-D warnings` of `build.rustdocflags", &[both], &[]);
    let kept = line("SR3003", "build.rustdocflags", &[gone], &["keep it for `cargo doc`"]);
    let deny = "[lints]\nwarnings = \"deny\"\n";
    let urls = "[lints]\nwarnings = \"deny\"\n\n[lints.rustdoc]\nbare_urls = { level = \"deny\", priority = 1 }\n";
    for (name, keys, expected, lints) in [
        ("deny", "warnings = 'deny'", vec![], Some(deny)),
        (
            "allow",
            "warnings = 'allow'",
            vec![],
            Some("[lints]\nwarnings = \"allow\"\n"),
        ),
        ("warn", "warnings = 'warn'", vec![], None),
        (
            "wrong",
            "warnings = true",
            vec![line("SR3002", "build.warnings", &["Cargo reads no such value"], &[])],
            None,
        ),
        (
            "same",
            "rustflags = '-Dwarnings'\nrustdocflags = '-Dwarnings'",
            vec![],
            Some(deny),
        ),
        (
            "docs",
            "rustdocflags = '-D warnings --html-in-header head.html -Drustdoc::bare-urls'",
            vec![
                kept.clone(),
                denied,
                line("SR3004", "-Drustdoc::bare-urls` of `build.rustdocflags", &[both], &[]),
            ],
            Some(urls),
        ),
        (
            "other",
            "warnings = 'allow'\nrustdocflags = '-D warnings'",
            vec![kept],
            Some("[lints]\nwarnings = \"allow\"\n"),
        ),
    ] {
        let config = format!("[build]\n{keys}\n");
        let manifest = package(name);
        let (lines, written) = import(
            name,
            &[
                ("Cargo.toml", &*manifest),
                ("src/lib.rs", ""),
                (".cargo/config.toml", &*config),
            ],
            &["subrosa.toml"],
        );
        assert_eq!(lines, expected, "{keys}");
        match lints {
            Some(lints) => assert!(written[0].contains(lints), "{keys}: {}", written[0]),
            None => assert!(!written[0].contains("[lints"), "{keys}: {}", written[0]),
        }
    }
    // The CPU of each `[target]` table fits the target of the table, not the machine that imports.
    let (lines, _) = import(
        "cpus",
        &[
            ("Cargo.toml", &package("cpus")),
            ("src/lib.rs", ""),
            (
                ".cargo/config.toml",
                "[target.x86_64-unknown-linux-gnu]\nrustflags = \"-Ctarget-cpu=native\"\n\
                 [target.aarch64-unknown-linux-gnu]\nrustflags = \"-Ctarget-cpu=native\"\n\
                 [target.aarch64-apple-darwin]\nrustflags = \"-Ctarget-cpu=native\"\n\
                 [target.'cfg(unix)']\nrustflags = \"-Ctarget-cpu=native\"\n",
            ),
        ],
        &[],
    );
    assert_eq!(
        lines
            .into_iter()
            .map(|(_, message, _, help)| (message, help))
            .collect::<Vec<_>>(),
        [
            (
                "aarch64-apple-darwin",
                "leave it out: rustc compiles for `apple-m1` by default, and each Mac with Apple silicon runs that code"
                    .to_owned()
            ),
            (
                "aarch64-unknown-linux-gnu",
                cpu("aarch64-unknown-linux-gnu", "neoverse-n1", neoverse)
            ),
            (
                "cfg(unix)",
                "name a CPU that each machine of the target has in its place, such as `x86-64-v3` for x86-64 or \
                 `neoverse-n1` for Arm servers, or leave it out"
                    .to_owned()
            ),
            ("x86_64-unknown-linux-gnu", linux),
        ]
        .map(|(platform, help)| (
            format!(
                ".cargo/config.toml: `-Ctarget-cpu=native` of `target.{platform}.rustflags` is not imported as written"
            ),
            vec![help]
        ))
    );
    // (b) The `[target]` tables of ripgrep and zed in a lone package, with `build.rustflags`.
    let tables = "[target.x86_64-pc-windows-msvc]\nrustflags = [\"-C\", \"target-feature=+crt-static\"]\n\
                  [target.i686-pc-windows-msvc]\nrustflags = [\"-C\", \"target-feature=+crt-static\"]\n\n\
                  [target.x86_64-unknown-linux-musl]\nrustflags = [\n  \"-C\", \"target-feature=+crt-static\",\n  \
                  \"-C\", \"link-self-contained=yes\",\n]\nrunner = \"qemu-x86_64\"\n\n\
                  [target.'cfg(all())']\nrustflags = [\"-C\", \"symbol-mangling-version=v0\", \"--cfg\", \"tokio_unstable\"]\n\n\
                  [target.'cfg(target_os = \"windows\")']\nrustflags = [\n    \"--cfg\",\n    \"windows_slim_errors\",\n    \
                  \"-C\",\n    \"target-feature=+crt-static\",\n]\nrunner = \"tools/run --quiet\"\n\n\
                  [target.aarch64-unknown-linux-gnu]\nrustflags = [\"-C\", \"link-arg=-fuse-ld=tools/ld\"]\n\n\
                  [build]\nrustflags = [\"-W\", \"unused_qualifications\", \"-C\", \"relocation-model=pic\"]\n\n\
                  [unstable]\nbuild-std = [\"core\", \"alloc\"]\nbuild-std-features = [\"compiler-builtins-mem\"]\n";
    let (lines, written) = import(
        "lone",
        &[
            ("Cargo.toml", &package("b")),
            ("src/lib.rs", ""),
            (".cargo/config.toml", tables),
        ],
        &["subrosa.toml"],
    );
    let [tokio_unstable, removal] = legacy("tokio_unstable");
    let [windows_slim_errors, _] = legacy("windows_slim_errors");
    let runner = "it becomes `runner` in the `[target]` entry of its platform: `sr test` and `sr bench` start each test \
                  through it, and its content keys the list of each test binary";
    assert_eq!(
        lines,
        [
            line(
                "SR3010",
                "--cfg tokio_unstable` of `target.cfg(all()).rustflags",
                &[&tokio_unstable, &removal],
                &[],
            ),
            line(
                "SR3010",
                "--cfg windows_slim_errors` of `target.cfg(target_os = \"windows\").rustflags",
                &[&windows_slim_errors, &removal],
                &[],
            ),
            line(
                "SR3004",
                "build.rustflags",
                &[
                    "subrosa adds it to the flags of each `[target]` entry that holds, where Cargo takes only those of the target"
                ],
                &[],
            ),
            line("SR3004", "target.cfg(target_os = \"windows\").runner", &[runner], &[]),
            line("SR3004", "target.x86_64-unknown-linux-musl.runner", &[runner], &[]),
            line(
                "SR3008",
                "unstable.build-std-features",
                &["subrosa selects it for a library that it builds, when the target has no C library"],
                &[],
            ),
            line(
                "SR3008",
                "unstable.build-std",
                &["subrosa builds both from `rust-src` for a target that has no published library"],
                &[],
            ),
        ]
    );
    let crt = "rustflags = [\"-C\", \"target-feature=+crt-static\"]\n";
    // Each table of the text before `[package]` starts with a blank line, as the import writes `[profile]`.
    let lone = format!(
        "{DEPS}\n[target.x86_64-pc-windows-msvc]\n{crt}\n[target.i686-pc-windows-msvc]\n{crt}\n\
         [target.x86_64-unknown-linux-musl]\nrustflags = [\"-C\", \"target-feature=+crt-static\", \"-C\", \
         \"link-self-contained=yes\"]\nrunner = [\"qemu-x86_64\"]\n\n\
         [target.aarch64-unknown-linux-gnu]\nrustflags = [\"-C\", \"link-arg=-fuse-ld=tools/ld\"]\n\n\
         [target.\"cfg(all())\"]\nrustflags = [\"-C\", \"relocation-model=pic\", \"-C\", \
         \"symbol-mangling-version=v0\", \"--cfg\", \"tokio_unstable\"]\n\n[target.\"cfg(target_os = \\\"windows\\\")\"]\n\
         rustflags = [\"--cfg\", \"windows_slim_errors\", \"-C\", \"target-feature=+crt-static\"]\n\
         runner = [\"tools/run\", \"--quiet\"]\n\
         {POLICY}\n[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = []\n\n\
         [lints]\nunused_qualifications = \"warn\"\n"
    );
    assert_eq!(written, [lone]);
}

/// Contract: `sr import` gives each item of Cargo the disposition of its row. For each line of
/// the fixture of the pinned Cargo, the test imports a lone package whose root file holds the sample of the line, or
/// whose environment does. Beside the lines of the package with no sample, the report has one line with the code of
/// the fixture line, or none for `-`. The written manifest then holds the native text of the line. Catches a key that
/// the import no longer reads, a row whose path in the import gives another code, a key that matches the wrong row,
/// and a key that the import drops with no line. Oracle: the fixture, by hand from the sources of Cargo 3960fa69b and
/// from the Cargo table, with the native text by hand from the native manifest and the manifest rules.
#[test]
fn the_import_gives_each_item_its_disposition() {
    let root = crate::scratch::Scratch::new("import-table").unwrap();
    let manifest = |name: &str| {
        format!(
            "package.name = \"{name}\"\npackage.version = \"0.1.0\"\npackage.edition = \"2021\"\npackage.publish = false\n"
        )
    };
    for (path, text) in [
        ("src/main.rs", String::new()),
        ("src/x.rs", String::new()),
        ("gen.rs", "fn main() {}\n".to_owned()),
        ("b/Cargo.toml", manifest("b") + "features.f = []\n"),
        ("b/src/lib.rs", String::new()),
    ] {
        fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        fs::write(root.join(path), text).unwrap();
    }
    // The coded lines of an import of the package with `sample` in the file of `kind`, and the root `subrosa.toml`.
    let import = |kind: &str, sample: &str| {
        let mut text = manifest("a");
        let mut env = crate::engine::inputs::Variables::default();
        let file = match kind {
            "config" => Some(".cargo/config.toml"),
            "toolchain" => Some("rust-toolchain.toml"),
            "manifest" => {
                // A key of the sample takes the place of the same key of the package, and of a key above it.
                let keys: Vec<&str> = sample.lines().filter_map(|line| line.split(" = ").next()).collect();
                let replaced = |key: &str| {
                    keys.iter()
                        .any(|own| own == &key || own.starts_with(&format!("{key}.")))
                };
                text = (text.lines())
                    .filter(|line| !replaced(line.split(" = ").next().unwrap_or_default()))
                    .map(|line| format!("{line}\n"))
                    .collect::<String>()
                    + sample;
                None
            }
            _ => {
                if let Some((name, value)) = sample.split_once('=') {
                    env.vars.insert(name.to_owned(), value.to_owned());
                }
                None
            }
        };
        for written in [
            "subrosa.toml",
            "subrosa.lock",
            "b/subrosa.toml",
            ".cargo/config.toml",
            "rust-toolchain.toml",
        ] {
            fs::remove_file(root.join(written)).unwrap_or_default();
        }
        // Each import writes the export over the Cargo files, so each one starts from the files of the team.
        fs::write(root.join("b/Cargo.toml"), manifest("b") + "features.f = []\n").unwrap();
        fs::write(root.join("Cargo.toml"), text).unwrap();
        if let Some(file) = file {
            fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            fs::write(root.join(file), sample).unwrap();
        }
        let set =
            [("index", ""), ("dist", ""), ("offline", "true")].map(|(key, value)| (key.to_owned(), value.to_owned()));
        let (imported, files) = match proposals(&root, &env, &set) {
            Ok(imported) => imported,
            Err(errors) => {
                return (
                    errors
                        .iter()
                        .map(|error| format!("{} {}", error.code, error.message))
                        .collect(),
                    String::new(),
                );
            }
        };
        // A line of the export names a native file. Its oracle is the export rules, not the table.
        let exported = |message: &str| {
            (message.split_once("`: "))
                .is_some_and(|(file, _)| file.ends_with("subrosa.toml") || file.ends_with("subrosa.lock"))
        };
        let lines: Vec<String> = (imported.report.iter())
            .filter(|line| crate::project::import::Class::of(line.code).is_some() && !exported(&line.message))
            .map(|line| format!("{} {}", line.code, line.message))
            .collect();
        (lines, files["subrosa.toml"].clone())
    };
    let (plain, _) = import("", "");
    let fixture = fs::read_to_string(crate::scratch::root().join("tests/fixtures/cargo/table.txt")).unwrap();
    let mut wrong = Vec::new();
    for line in fixture
        .lines()
        .filter(|line| !line.starts_with('#') && !line.starts_with("command ") && !line.starts_with("flag "))
    {
        let mut words = line.splitn(4, ' ');
        let (kind, item, code, rest) = (words.next(), words.next(), words.next(), words.next());
        let (Some(kind), Some(item), Some(code), Some(rest)) = (kind, item, code, rest) else {
            panic!("a line of the fixture has no sample: {line}");
        };
        let (sample, native) = rest.split_once(" => ").unwrap_or((rest, ""));
        let (mut lines, written) = import(kind, &sample.replace("\\n", "\n"));
        for known in &plain {
            if let Some(at) = lines.iter().position(|line| line == known) {
                lines.remove(at);
            }
        }
        let native = native.replace("\\n", "\n");
        let held = match native.strip_suffix('$') {
            Some(end) => written.ends_with(end),
            None => written.contains(&native),
        };
        let ok = match code {
            "-" => lines.is_empty() && held,
            code => matches!(&lines[..], [line] if line.starts_with(&format!("{code} "))),
        };
        if !ok {
            wrong.push(format!(
                "{item}: {lines:?}{}",
                if held { String::new() } else { format!("\n{written}") }
            ));
        }
    }
    fs::remove_dir_all(&root).unwrap_or_default();
    assert_eq!(wrong, Vec::<String>::new());
}

/// Contract (the verification load): the check of an import compares a dependency of a package on itself
/// by the name and the kind of the crate that it names. Cargo lists the crates of a package in the order of its
/// manifest, and native discovery in its own order, so the place of the library differs when `[[bin]]` comes before
/// `[lib]`. Catches a SR3005 on a correct import, which failed the import of zed (`crates/collab`). Oracle: the manifest
/// of zed `collab` at 76659a55, cut to its targets, its feature, and its dependency on itself.
#[test]
fn a_dependency_on_itself_compares_by_its_crate() {
    let root = crate::scratch::Scratch::new("import-itself").unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    for file in ["src/lib.rs", "src/main.rs"] {
        fs::write(root.join(file), "").unwrap();
    }
    let manifest = "[package]\nname = \"c\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n\
                    [[bin]]\nname = \"c\"\n\n[features]\ntest-support = []\n\n[lib]\ntest = false\n\n\
                    [dev-dependencies]\nc = { path = \".\", features = [\"test-support\"] }\n";
    fs::write(root.join("Cargo.toml"), manifest).unwrap();
    let set = [("index", ""), ("dist", "")].map(|(key, value)| (key.to_owned(), value.to_owned()));
    let imported = Runtime::new()
        .unwrap()
        .run(async |runtime| super::import(runtime, &root, &Default::default(), &set).await)
        .unwrap();
    let codes: Vec<&str> = imported.report.iter().map(|line| line.code).collect();
    let written = fs::read_to_string(root.join("subrosa.toml")).unwrap_or_default();
    fs::remove_dir_all(&root).unwrap_or_default();
    assert_eq!(
        (codes, written.contains("[test-deps]\nc = [\"test-support\"]\n")),
        (Vec::<&str>::new(), true),
        "{written}"
    );
}

/// Contract: a dependency of a package on itself gives its library, by the name of the package, by the name of the
/// library or by a name of its own. A feature can name it too.
/// Catches an entry that names no crate, member, or shared requirement, so the load of the import fails with SR1006
/// (servo `components/net`), and a lost entry, so it fails with SR1013 (agave `rpc`). Oracle: the manifests of servo
/// `components/net` at v0.8.0 and agave `rpc` at 5bb304027, cut to the library, a feature, and the dependency on itself,
/// and by hand for the third name.
#[test]
fn a_dependency_on_itself_names_its_library() {
    for (package, tables, entry) in [
        (
            "servo-net",
            "[lib]\nname = \"net\"\n\n[features]\ntest-util = []\n\n\
             [dev-dependencies]\nnet = { package = \"servo-net\", path = \".\", features = [\"test-util\"] }\n",
            "net = [\"test-util\"]",
        ),
        (
            "solana-rpc",
            "[lib]\nname = \"solana_rpc\"\n\n[features]\nutils = []\ndev = [\"solana-rpc/utils\"]\n\n\
             [dev-dependencies]\nsolana-rpc = { path = \".\", features = [\"dev\"] }\n",
            "solana-rpc = [\"dev\"]",
        ),
        (
            "renamed",
            "[lib]\nname = \"other\"\n\n[features]\nutils = []\n\n\
             [dev-dependencies]\nthird = { package = \"renamed\", path = \".\", features = [\"utils\"] }\n",
            "third = { package = \"renamed\", features = [\"utils\"] }",
        ),
    ] {
        let root = crate::scratch::Scratch::new("import-itself-lib").unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), "").unwrap();
        let manifest = format!(
            "[package]\nname = \"{package}\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n{tables}"
        );
        fs::write(root.join("Cargo.toml"), manifest).unwrap();
        let set = [("index", ""), ("dist", "")].map(|(key, value)| (key.to_owned(), value.to_owned()));
        let imported = Runtime::new()
            .unwrap()
            .run(async |runtime| super::import(runtime, &root, &Default::default(), &set).await)
            .unwrap();
        let codes: Vec<&str> = imported.report.iter().map(|line| line.code).collect();
        let written = fs::read_to_string(root.join("subrosa.toml")).unwrap_or_default();
        fs::remove_dir_all(&root).unwrap_or_default();
        assert_eq!(
            (codes, written.contains(&format!("[test-deps]\n{entry}\n"))),
            (Vec::<&str>::new(), true),
            "{written}"
        );
    }
}

/// Contract: `build-override` becomes `[profile.<name>.host]`, `package."*"` becomes `[profile.<name>.packages."*"]`,
/// and `package.<spec>` becomes `[profile.<name>.packages.<name>]`. `[profile.<name>.deps]` holds each dependency
/// setting of Cargo that `package."*"` does not set. The built-in `test` holds each table of `dev`, as Cargo's `test`
/// inherits it. A spec with a version is SR3004, because the table takes each version of the package. A setting with no
/// native value keeps its line. The export gives no line for the host setting: `packages."*"` reaches a host unit of a
/// dependency before `[profile.<name>.host]`, as Cargo gives `package."*"` before `build-override`. A Cargo profile
/// `fuzz` is the built-in of subrosa, whose target units take the flags of libFuzzer, and its line says so. Cargo
/// ignores `inherits` in a table of a package, so the import drops it with a SR3002 line. Catches a table left out or
/// written into the profile, a key of `*` that a Cargo default of `deps` repeats, a `test` that drops the tables of
/// `dev`, a profile `fuzz` that changes with no word, and an `inherits` in a native table of a package, which the load
/// refuses. Oracle: the import rules of profiles and profiles.md of Cargo 3960fa69b, by hand, and the unit graph of the
/// pinned Cargo for `[profile.dev.package.a] inherits = "release"`, whose unit keeps `opt_level` 0.
#[test]
fn the_tables_of_a_profile_import_into_their_native_homes() {
    let root = crate::scratch::Scratch::new("import-tables").unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "").unwrap();
    let manifest = "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n\
                    [profile.dev.build-override]\nopt-level = 2\nstrip = \"debuginfo\"\n\n\
                    [profile.dev.package.\"*\"]\nopt-level = 1\n\n[profile.dev.package.syn]\nopt-level = 3\ninherits = \"release\"\n\n\
                    [profile.dev.package.\"serde@1.0.0\"]\ncodegen-units = 1\n\n\
                    [profile.fuzz]\ninherits = \"release\"\n";
    fs::write(root.join("Cargo.toml"), manifest).unwrap();
    let set = [("index", ""), ("dist", "")].map(|(key, value)| (key.to_owned(), value.to_owned()));
    let imported = Runtime::new()
        .unwrap()
        .run(async |runtime| super::import(runtime, &root, &Default::default(), &set).await)
        .unwrap();
    let lines: Vec<String> = (imported.report.iter())
        .filter(|line| line.message.contains("profile"))
        .map(|line| format!("{} {}", line.code, line.message))
        .collect();
    let fuzz: Vec<&str> = (imported.report.iter())
        .filter(|line| line.message.contains("profile.fuzz"))
        .flat_map(|line| line.notes.iter().map(String::as_str))
        .collect();
    let written = fs::read_to_string(root.join("subrosa.toml")).unwrap();
    fs::remove_dir_all(&root).unwrap_or_default();
    let tables = |name: &str| {
        format!(
            "\n[profile.{name}.deps]\ndebug = \"full\"\n\n[profile.{name}.host]\nopt-level = 2\n\n\
             [profile.{name}.packages.\"*\"]\nopt-level = 1\n\n[profile.{name}.packages.syn]\nopt-level = 3\n\n\
             [profile.{name}.packages.serde]\ncodegen-units = 1\n"
        )
    };
    assert_eq!(
        (
            lines,
            written.contains(&tables("dev")),
            written.contains(&tables("test"))
        ),
        (
            vec![
                "SR3002 Cargo.toml: `profile.dev.build-override.strip` is not imported as written".to_owned(),
                "SR3002 Cargo.toml: `profile.dev.package.syn.inherits` is not imported as written".to_owned(),
                "SR3004 Cargo.toml: `profile.dev.package.serde@1.0.0.codegen-units` is not imported as written"
                    .to_owned(),
                "SR3004 Cargo.toml: `profile.fuzz.inherits` is not imported as written".to_owned(),
            ],
            true,
            true
        ),
        "{written}"
    );
    let why = "`fuzz` is a built-in profile of subrosa, and each target unit in it takes the flags of libFuzzer. It takes \
               the settings of `release`";
    assert_eq!(fuzz, [why]);
}

/// Contract: each alias of Cargo is one SR3009 line whose note is the `sr` command that takes its
/// place, also an alias of the environment. A first word that names an alias, or an alias of Cargo such as `b`, takes
/// its words. Each later word takes the row of its flag: a kept spelling stays, and the words after `--` stay where subrosa
/// passes them on. A word that only sets the output of Cargo goes, and the value of `--color` with it. A word with no
/// form makes the line SR3002, also a kept spelling that the command of subrosa does not take, and a cycle of aliases is SR3002
/// too. Catches an alias of an alias left as a word, words after `--` translated, an output word kept, a cycle that never
/// ends, an alias of the environment with no command, and a SR3009 command that subrosa refuses (`sr fmt -p core`). Oracle:
/// the `[alias]` tables of rust-analyzer at 2ad81e72 and of rustls at f04804fa (the corpus revisions), and the alias
/// `xtask` of this repository as `sr-xtask`, with the alias commands of the Cargo table, by hand. `cargo
/// fmt` takes `-p` (`cargo fmt --help` of the pinned toolchain), and `sr fmt --help` lists no `-p`.
#[test]
fn each_alias_gets_its_sr_command() {
    let root = crate::scratch::Scratch::new("import-alias").unwrap();
    // The `[alias]` of rust-analyzer, the alias of rustls, the alias of this repository, output words, and a cycle.
    let config = "[alias]\nxtask = \"run --package xtask --bin xtask --\"\ntq = \"test -- -q\"\nqt = \"tq\"\n\
                  lint = \"clippy --all-targets -- --cap-lints warn\"\n\
                  codegen = \"run --package xtask --bin xtask -- codegen\"\n\
                  dist = \"run --package xtask --bin xtask -- dist\"\n\
                  fmt-unstable = [\"fmt\", \"--all\", \"--\", \"--config-path\", \".rustfmt.unstable.toml\"]\n\
                  fmt-core = \"fmt -p core\"\n\
                  sr-xtask = \"run --quiet --locked --package xtask --\"\n\
                  loud = \"check -vv --color always --verbose\"\nloop = \"cycle\"\ncycle = \"loop --release\"\n";
    for (path, text) in [
        ("Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\n"),
        ("src/main.rs", ""),
        (".cargo/config.toml", config),
    ] {
        fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        fs::write(root.join(path), text).unwrap();
    }
    let mut env = crate::engine::inputs::Variables::default();
    env.vars
        .insert("CARGO_ALIAS_REL".to_owned(), "b --release -F x".to_owned());
    let set = [("index", ""), ("dist", "")].map(|(key, value)| (key.to_owned(), value.to_owned()));
    let imported = Runtime::new()
        .unwrap()
        .run(async |runtime| super::import(runtime, &root, &env, &set).await)
        .unwrap();
    fs::remove_dir_all(&root).unwrap_or_default();
    let lines: Vec<(&str, String, String)> = (imported.report.iter())
        .filter(|line| line.message.contains("alias") || line.message.contains("ALIAS"))
        .map(|line| (line.code, line.message.clone(), line.notes.join("\n")))
        .collect();
    let line = |code, file: &str, what: &str, note: &str| {
        (
            code,
            format!("{file}: `{what}` is not imported as written"),
            note.to_owned(),
        )
    };
    let config = |code, name: &str, note: &str| line(code, ".cargo/config.toml", &format!("alias.{name}"), note);
    let sr = |command: &str| format!("run `sr {command}` in its place");
    assert_eq!(
        lines,
        [
            config("SR3002", "cycle", "the aliases form a cycle: `loop`, `cycle`, `loop`"),
            config("SR3002", "fmt-core", "`-p`: the import has no form of subrosa for it"),
            config(
                "SR3002",
                "fmt-unstable",
                "`--config-path`: `sr fmt` takes no such word, so its settings go in `rustfmt.toml`"
            ),
            config(
                "SR3002",
                "lint",
                "`--cap-lints`: `sr check` passes no word to Clippy, so lint levels go in `[lints]`"
            ),
            config("SR3002", "loop", "the aliases form a cycle: `cycle`, `loop`, `cycle`"),
            config("SR3009", "codegen", &sr("run --package xtask --bin xtask -- codegen")),
            config("SR3009", "dist", &sr("run --package xtask --bin xtask -- dist")),
            config("SR3009", "loud", &sr("check")),
            config("SR3009", "qt", &sr("test -- -q")),
            config("SR3009", "sr-xtask", &sr("run --locked --package xtask --")),
            config("SR3009", "tq", &sr("test -- -q")),
            config("SR3009", "xtask", &sr("run --package xtask --bin xtask --")),
            line(
                "SR3009",
                "the environment",
                "CARGO_ALIAS_REL",
                &sr("build --release -F x")
            ),
        ]
    );
}

/// Contract (the rows of `profile.<name>.<key>`, `patch.<source>`, and `paths`): the import writes each
/// profile key of the root `.cargo/config.toml` into the root `[profile.<name>]`, over the value of `Cargo.toml`, and
/// each line of a profile value names the file of its setting. Its `build-override` becomes `[profile.<name>.host]`,
/// which the built-in `bench` holds too, as Cargo inherits it from `release`. A `[patch]` of crates-io of the configuration is a root
/// `[patch]` entry, over the entry of `Cargo.toml` for the same package. Each package at or below a path of `paths` is
/// a root `[patch]` path entry, also below a virtual manifest, with one SR3004 line, and a path with no package is
/// SR3002. The walk of a path takes no link, no hidden directory, no directory with `.git`, and no `target` beside a
/// `Cargo.toml`. A configuration file above the root is no project policy, so each such key is SR3002 and the import
/// writes none. Catches the value of the manifest over the configuration, a line that names the wrong file, a path
/// override with no entry, a package below a path left out, and a key of a file above the root written into the
/// project. Oracle: `config.md` of Cargo 3960fa69b (`[profile]` overrides `Cargo.toml`, the `[patch]` of a
/// configuration wins, and a path is relative to the parent of `.cargo`), its `RecursivePathSource` (`read_packages` in
/// `sources/path.rs`: the walk and the directories that it skips), and the rows of the Cargo table, with the native
/// text by hand from the native manifest and the git source rules.
/// Explicit path dependencies include packages outside the walk and inside hidden directories.
/// Workspace defaults resolve their paths. Cycles add each physical package once.
#[test]
fn the_root_configuration_writes_its_profiles_and_patches() {
    let outer = crate::scratch::Scratch::new("import-writer").unwrap();
    let root = outer.join("project");
    let package = |name: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    for (path, text) in [
        (
            ".cargo/config.toml",
            "paths = [\"x\"]\n\n[profile.dev]\nopt-level = 1\n\n[patch.crates-io]\nz = { path = \"z\" }\n".to_owned(),
        ),
        (
            "project/Cargo.toml",
            package("a")
                + "publish = false\n\n[profile.release]\nlto = \"thin\"\nopt-level = 2\npanic = \"immediate-abort\"\n\n[patch.crates-io]\n\
                   b = { path = \"old\" }\n",
        ),
        ("project/src/main.rs", String::new()),
        (
            "project/.cargo/config.toml",
            "paths = [\"p\", \"none\"]\n\n[profile.release]\nlto = true\nsplit-debuginfo = \"packed\"\n\n\
             [profile.release.build-override]\nopt-level = 0\n\n[patch.crates-io]\nb = { path = \"b\" }\n"
                .to_owned(),
        ),
        ("project/b/Cargo.toml", package("b")),
        ("project/b/src/lib.rs", String::new()),
        (
            "project/p/Cargo.toml",
            package("p-pkg")
                + "\n[workspace]\n[workspace.dependencies]\np-away = { path = \"../away\" }\np-named = { path = \".named\" }\n\n[dependencies]\np-away = { path = \"../away\" }\np-named.workspace = true\n",
        ),
        (
            "project/away/Cargo.toml",
            package("p-away") + "\n[dependencies]\np-pkg = { path = \"../p\" }\n",
        ),
        (
            "project/p/.named/Cargo.toml",
            package("p-named") + "\n[dependencies]\np-away.workspace = true\n",
        ),
        ("project/p/src/lib.rs", String::new()),
        ("project/p/inner/Cargo.toml", package("p-inner")),
        (
            "project/p/group/Cargo.toml",
            "[workspace]\nmembers = [\"leaf\"]\n".to_owned(),
        ),
        ("project/p/group/leaf/Cargo.toml", package("p-leaf")),
        ("project/p/.hidden/Cargo.toml", package("p-hidden")),
        ("project/p/target/Cargo.toml", package("p-target")),
        ("project/p/vendored/Cargo.toml", package("p-vendored")),
        ("project/p/vendored/.git", "gitdir: elsewhere\n".to_owned()),
    ] {
        fs::create_dir_all(outer.join(path).parent().unwrap()).unwrap();
        fs::write(outer.join(path), text).unwrap();
    }
    for dir in [
        "away",
        "p/.named",
        "p/inner",
        "p/group/leaf",
        "p/.hidden",
        "p/target",
        "p/vendored",
    ] {
        let src = root.join(dir).join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("lib.rs"), "").unwrap();
    }
    // A link to `b` stays outside the walk, so the report names `b` once.
    #[cfg(unix)]
    std::os::unix::fs::symlink("../b", root.join("p/linked")).unwrap();
    let set = [("index", ""), ("dist", "")].map(|(key, value)| (key.to_owned(), value.to_owned()));
    let (imported, files) = proposals(&root, &Default::default(), &set).unwrap();
    let lines: Vec<(&str, String, String)> = (report(&imported, &outer).into_iter())
        .filter(|line| crate::project::import::Class::of(line.code).is_some())
        .map(|line| (line.code, line.message.clone(), line.notes.join("\n")))
        .collect();
    let written = files["subrosa.toml"].clone();
    let above = outer.join(".cargo").join("config.toml").display().to_string();
    fs::remove_dir_all(&outer).unwrap_or_default();
    let line = |code, file: &str, what: &str, note: &str| {
        (
            code,
            format!("{file}: `{what}` is not imported as written"),
            note.to_owned(),
        )
    };
    let config = ".cargo/config.toml";
    let patch = "subrosa takes a `[patch]` only from the root `subrosa.toml`";
    let paths = "it becomes a root `[patch]` path entry for each package at or below each path: a patch takes part in \
                 resolution, and a path override did not";
    assert_eq!(
        lines,
        [
            line("SR3002", config, "none` of `paths", "it holds no package"),
            line("SR3002", &above, "patch.crates-io.z", patch),
            line("SR3002", &above, "paths", patch),
            line(
                "SR3002",
                &above,
                "profile.dev.opt-level",
                "subrosa takes a profile only from the root `subrosa.toml`"
            ),
            line(
                "SR3002",
                "Cargo.toml",
                "profile.release.panic",
                "native profiles have no such value"
            ),
            line("SR3004", config, "paths", paths),
        ]
    );
    assert_eq!(
        written,
        format!(
            "\n[profile.release]\nlto = \"fat\"\nopt-level = 2\nsplit-debuginfo = \"packed\"\n\n[profile.release.host]\nopt-level = 0\n{DEPS}\n\
             [profile.bench]\nlto = \"fat\"\nopt-level = 2\nsplit-debuginfo = \"packed\"\n\n[profile.bench.host]\nopt-level = 0\n\n\
             [patch]\nb = {{ path = \"b\", from = \"crates-io\", domain = \"default\" }}\np-pkg = {{ path = \"p\" }}\np-away = {{ path = \"away\" }}\n\
             p-named = {{ path = \"p/.named\" }}\np-leaf = {{ path = \"p/group/leaf\" }}\np-inner = {{ path = \"p/inner\" }}\n{POLICY}\n\
             [package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = []\n"
        )
    );
}

/// Contract (the row of `patch.<source>`): the translation and the verification load take one `[patch]`: the
/// `[patch]` of the root `.cargo/config.toml`, over the entry of `Cargo.toml` for the same source and package. A
/// dependency that a patch of the configuration points at a member names that member. A dependency whose patch of the
/// manifest the configuration points outside the members keeps its source. Catches the `[patch]` of the manifest alone
/// in a lowering: a member edge where Cargo builds the path of the configuration (SR6013), and a registry edge where
/// Cargo builds the member (SR9001). Oracle: `Workspace::root_patch` of Cargo 3960fa69b (each entry of the
/// configuration goes over the entry of the manifest with its source and name), with the native text by hand from
/// the native manifest and the manifest rules.
/// An inherited member version must match the dependency before a patch binds that member.
/// A nonmatching version stays on its registry. Catches unconditional member binding and missing inherited versions.
/// With no store, the export gives one SR3015 line: it cannot check the edges of a tree.
#[test]
fn a_patch_of_the_configuration_names_the_package_that_cargo_builds() {
    let root = crate::scratch::Scratch::new("import-patched").unwrap();
    let package = |name: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    for (path, text) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\", \"alpha\", \"b\", \"c\"]\nresolver = \"2\"\n\n[workspace.package]\nversion = \"3.0.0\"\n\n[patch.crates-io]\nc = { path = \"c\" }\n"
                .to_owned(),
        ),
        (
            ".cargo/config.toml",
            "[patch.crates-io]\nalpha = { path = \"alpha\" }\nb = { path = \"b\" }\nc = { path = \"vendor/c\" }\n"
                .to_owned(),
        ),
        (
            "a/Cargo.toml",
            package("a") + "\n[dependencies]\nalpha = \"2\"\nb = \"3\"\nc = \"0.1\"\n",
        ),
        (
            "alpha/Cargo.toml",
            "[package]\nname = \"alpha\"\nversion.workspace = true\nedition = \"2021\"\n".to_owned(),
        ),
        (
            "b/Cargo.toml",
            package("b").replace("version = \"0.1.0\"", "version.workspace = true"),
        ),
        ("c/Cargo.toml", package("c")),
        ("vendor/c/Cargo.toml", package("c")),
    ] {
        fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        fs::write(root.join(path), text).unwrap();
    }
    for dir in ["a", "alpha", "b", "c", "vendor/c"] {
        fs::create_dir_all(root.join(dir).join("src")).unwrap();
        fs::write(root.join(dir).join("src/lib.rs"), "").unwrap();
    }
    let index = crate::scratch::root().join("tests/fixtures/registry");
    let set =
        [("index", index.display().to_string()), ("dist", String::new())].map(|(key, value)| (key.to_owned(), value));
    let imported = Runtime::new()
        .unwrap()
        .run(async |runtime| super::import(runtime, &root, &Default::default(), &set).await)
        .unwrap();
    let lines: Vec<(&str, String)> = (report(&imported, &root).into_iter())
        .map(|line| (line.code, line.message.clone()))
        .collect();
    let written = ["subrosa.toml", "a/subrosa.toml"].map(|file| fs::read_to_string(root.join(file)).unwrap());
    fs::remove_dir_all(&root).unwrap_or_default();
    assert_eq!(
        lines,
        [(
            "SR3004",
            "Cargo.toml: `workspace.resolver` is not imported as written".to_owned()
        ),]
    );
    assert_eq!(
        written,
        [
            format!(
                "[workspace]\nmembers = [\"a\", \"alpha\", \"b\", \"c\"]\nversion = \"3.0.0\"\n{DEPS}\n[patch]\n\
                 alpha = {{ path = \"alpha\", from = \"crates-io\", domain = \"default\" }}\n\
                 b = {{ path = \"b\", from = \"crates-io\", domain = \"default\" }}\n\
                 c = {{ path = \"vendor/c\", from = \"crates-io\", domain = \"default\" }}\n{POLICY}"
            ),
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = true\n\n[deps]\nalpha = { version = \"2\", registry = \"crates-io\" }\nb = { member = \"b\", version = \"3\" }\n\
             c = { version = \"0.1\", registry = \"crates-io\" }\n"
                .to_owned(),
        ]
    );
}

/// Contract: the root keeps text and rebases relative paths.
/// Forced values get SR3004. Paths outside the root get SR3002. Ancestor entries get SR3006.
/// Catches relative values written as text, unreported forced values, invalid types, and the loss of the final separator of the workspace root.
/// Oracle: the environment mappings of the Cargo table, applied by hand to these files.
#[test]
fn the_env_of_cargo_imports_into_the_root_env() {
    let host = crate::scratch::Scratch::new("import-env").unwrap();
    let root = host.join("project");
    for (file, text) in [
        (
            ".cargo/config.toml",
            "[env]\nANCESTOR = \"outer\"\nSHADOWED = \"outer\"\n",
        ),
        (
            "project/Cargo.toml",
            "[package]\nname = \"env\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n",
        ),
        ("project/src/lib.rs", ""),
        (
            "project/.cargo/config.toml",
            "[env]\nZED_WORKSPACE = \"1\"\nMACOSX_DEPLOYMENT_TARGET = \"11.0\"\nFIXTURES = { value = \"./tests/fixtures\", relative = true }\nFORCED = { value = \"native\", force = true }\nSHADOWED = \"inner\"\nOUTSIDE = { value = \"../outside\", relative = true }\nAT_ROOT = { value = \".\", relative = true }\nBAD_FORCE = { value = \"bad\", force = \"yes\" }\nBAD_RELATIVE = { value = \"bad\", relative = \"yes\" }\nCARGO_WORKSPACE_ROOT_DIR = { value = \"\", relative = true }\nNONSTRING = 42\nUNKNOWN = { value = \"kept\", extra = true }\n",
        ),
    ] {
        let path = host.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let set = [("index", ""), ("dist", ""), ("offline", "true")].map(|(key, value)| (key.to_owned(), value.to_owned()));
    let imported = Runtime::new()
        .unwrap()
        .run(async |runtime| super::import(runtime, &root, &Default::default(), &set).await.unwrap());
    let lines: Vec<_> = report(&imported, &host)
        .into_iter()
        .filter(|line| line.message.contains("env."))
        .map(|line| (line.code, line.message.clone(), line.notes.clone()))
        .collect();
    assert_eq!(
        lines,
        [
            (
                "SR3002",
                ".cargo/config.toml: `env.BAD_FORCE.force` is not imported as written".to_owned(),
                vec!["Cargo reads a boolean for `force`".to_owned()]
            ),
            (
                "SR3002",
                ".cargo/config.toml: `env.BAD_RELATIVE.relative` is not imported as written".to_owned(),
                vec!["Cargo reads a boolean for `relative`".to_owned()]
            ),
            (
                "SR3002",
                ".cargo/config.toml: `env.NONSTRING` is not imported as written".to_owned(),
                vec!["Cargo reads a string value for this variable".to_owned()]
            ),
            (
                "SR3002",
                ".cargo/config.toml: `env.OUTSIDE` is not imported as written".to_owned(),
                vec!["the path must stay inside the workspace".to_owned()]
            ),
            (
                "SR3002",
                ".cargo/config.toml: `env.UNKNOWN.extra` is not imported as written".to_owned(),
                vec!["Cargo has no such key".to_owned()]
            ),
            (
                "SR3006",
                format!(
                    "{}: `env.ANCESTOR` is not imported as written",
                    host.join(".cargo").join("config.toml").display()
                ),
                vec![
                    "it is machine policy, which no project sets: set `ANCESTOR` in the environment of subrosa"
                        .to_owned()
                ]
            ),
            (
                "SR3004",
                ".cargo/config.toml: `env.FORCED.force` is not imported as written".to_owned(),
                vec!["each native entry always holds, also when the shell sets the variable".to_owned()]
            ),
        ]
    );
    assert_eq!(
        fs::read_to_string(root.join("subrosa.toml")).unwrap(),
        format!(
            "{DEPS}\n[env]\nZED_WORKSPACE = \"1\"\nMACOSX_DEPLOYMENT_TARGET = \"11.0\"\nFIXTURES = {{ path = \"tests/fixtures\" }}\n\
             FORCED = \"native\"\nSHADOWED = \"inner\"\nAT_ROOT = {{ path = \".\" }}\nCARGO_WORKSPACE_ROOT_DIR = {{ path = \"\" }}\nUNKNOWN = \"kept\"\n{POLICY}\n[package]\nname = \"env\"\nversion = \"0.1.0\"\n\
             edition = \"2021\"\npublish = []\n"
        )
    );
    for file in ["subrosa.toml", "subrosa.lock"] {
        fs::remove_file(root.join(file)).unwrap_or_default();
    }
    // The first import wrote the export over `Cargo.toml`, so the second one takes the file of the team again.
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"env\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n",
    )
    .unwrap();
    fs::write(root.join(".cargo/config.toml"), "env = 1\n").unwrap();
    let imported = Runtime::new()
        .unwrap()
        .run(async |runtime| super::import(runtime, &root, &Default::default(), &set).await.unwrap());
    let invalid: Vec<_> = report(&imported, &host)
        .into_iter()
        .filter(|line| line.code == "SR3002")
        .map(|line| (line.message.clone(), line.notes.clone()))
        .collect();
    assert_eq!(
        invalid,
        [(
            ".cargo/config.toml: `env` is not imported as written".to_owned(),
            vec!["Cargo reads a table for `env`".to_owned()]
        )]
    );
}

/// Neither a member's manifest nor a parent configuration can supply a project patch.
#[test]
fn import_preserves_git_patches_outside_the_workspace_root() {
    let patch = "[patch.'https://example.org/editor']\nloader = { path = '../loader' }\n";
    let app = "[package]\nname = 'app'\nversion = '1.0.0'\nedition = '2021'\n";
    for (parent, member) in [(patch, app.to_owned()), ("", format!("{app}{patch}"))] {
        let outer = crate::scratch::Scratch::new("git-patch-scope").unwrap();
        let root = outer.join("project");
        write_files(
            &outer,
            &[
                (".cargo/config.toml", parent),
                ("project/.cargo/config.toml", "[build]\njobs = 2\n"),
                ("project/Cargo.toml", "[workspace]\nmembers = ['app']\nresolver = '2'\n"),
                ("project/app/Cargo.toml", &member),
                ("project/app/src/lib.rs", ""),
            ],
        );
        let errors = import_at(&root).unwrap_err();
        assert!(errors.iter().any(|e| e.code == "SR3003"), "{errors:?}");
        assert!(!root.join("subrosa.toml").exists());
        assert_eq!(fs::read_to_string(root.join("app/Cargo.toml")).unwrap(), member);
        assert_eq!(fs::read_to_string(outer.join(".cargo/config.toml")).unwrap(), parent);
    }
}

/// Git patches occupy both `loader` and `crates-io-loader`. The registry patch still binds the same member.
#[test]
fn git_patches_bind_a_member_without_rewriting_git_dependencies() {
    let root = crate::scratch::Scratch::new("git-patch-member").unwrap();
    let workspace = "[workspace]\nmembers = ['app', 'client', 'loader', 'tool']\nresolver = '2'\n\
                     [workspace.dependencies]\nloader = { git = 'https://example.org/editor', branch = 'main' }\n\
                     [patch.'https://github.com/Example/Editor.git/']\ncrates-io-loader = { package = 'loader', path = 'loader' }\n\
                     [patch.crates-io]\nloader = { path = 'loader' }\n";
    let config = "[patch.'https://example.org/editor']\nloader = { path = 'loader' }\n";
    // Import only updates an existing Cargo.lock.
    let lock = "version = 4\n[[package]]\nname = 'loader'\nversion = '1.0.0'\n";
    write_files(
        &root,
        &[
            ("Cargo.toml", workspace),
            (".cargo/config.toml", config),
            ("Cargo.lock", lock),
        ],
    );
    for (member, deps) in [
        (
            "app",
            "loader = { git = 'https://github.com/example/editor', tag = 'one' }",
        ),
        ("client", "loader.workspace = true"),
        ("loader", ""),
        ("tool", "loader = '1'"),
    ] {
        let manifest = format!("[package]\nname='{member}'\nversion='1.0.0'\nedition='2021'\n[dependencies]\n{deps}\n");
        write_files(
            &root.join(member),
            &[("Cargo.toml", manifest.as_str()), ("src/lib.rs", "")],
        );
    }
    let set = [("offline", "true"), ("dist", "")].map(|(k, v)| (k.to_owned(), v.to_owned()));
    let (imported, _) = proposals(&root, &Default::default(), &set).unwrap();
    let locked = crate::format::lock::cargo::read(&fs::read(root.join("Cargo.lock")).unwrap()).unwrap();
    assert_eq!(locked.len(), 4, "{:?}", imported.report);
    assert!(locked.iter().any(|p| p.name == "loader" && p.source.is_none()));
    assert_eq!(
        locked.iter().find(|p| p.name == "tool").unwrap().dependencies,
        ["loader"]
    );
    for (member, url, kind, reference) in [
        ("app", "https://github.com/example/editor", "tag", "one"),
        ("client", "https://example.org/editor", "branch", "main"),
    ] {
        assert_eq!(
            locked.iter().find(|p| p.name == member).unwrap().dependencies,
            ["loader"]
        );
        let bytes = fs::read(root.join(member).join("Cargo.toml")).unwrap();
        let doc = crate::format::toml::parse(&bytes).unwrap();
        let deps = doc.table(doc.root(), "dependencies").unwrap().unwrap();
        let loader = doc.table(deps, "loader").unwrap().unwrap();
        assert_eq!(doc.string(loader, "git").unwrap(), Some(url));
        assert_eq!(doc.string(loader, kind).unwrap(), Some(reference));
    }
}

/// Cargo configuration overrides the matching registry and key. A crates.io patch of the same package stays distinct.
/// The unused Git replacement must stop publication without dropping the supported entries from the plan.
#[test]
fn named_registry_patches_keep_their_scope() {
    let root = crate::scratch::Scratch::new("import-registry-patch").unwrap();
    let manifest = "[workspace]\nmembers = [\"a\", \"core\"]\nresolver = \"2\"\n\n\
                    [patch.corp]\nrenamed = { package = \"core\", path = \"old\" }\n\
                    unused = { git = \"https://example.com/unused\", rev = \"0123456789012345678901234567890123456789\" }\n";
    for (file, text) in [
        ("Cargo.toml", manifest),
        (
            ".cargo/config.toml",
            "[registries.corp]\nindex = \"sparse+https://corp.example/index/\"\n\n[patch.corp]\nrenamed = { package = \"core\", path = \"core\" }\n",
        ),
        (
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ncore = { version = \"0.1\", registry = \"corp\" }\n",
        ),
        (
            "core/Cargo.toml",
            "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("a/src/lib.rs", ""),
        ("core/src/lib.rs", ""),
    ] {
        fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
        fs::write(root.join(file), text).unwrap();
    }
    let set = [("index", ""), ("dist", ""), ("offline", "true")].map(|(key, value)| (key.to_owned(), value.to_owned()));
    for collision in [false, true] {
        let text = if collision {
            format!("{manifest}\n[patch.crates-io]\ncore = {{ path = \"core\" }}\n")
        } else {
            manifest.to_owned()
        };
        fs::write(root.join("Cargo.toml"), text).unwrap();
        let (imported, files) = proposals(&root, &Default::default(), &set).unwrap();
        let lines: Vec<_> = report(&imported, &root)
            .into_iter()
            .filter(|line| line.message.contains("patch.") || line.code == "SR3005")
            .map(|line| (line.code, line.message.as_str(), line.notes.join("\n")))
            .collect();
        assert!(lines.is_empty(), "{lines:?}");
        assert!(
            imported
                .report
                .iter()
                .any(|line| line.code == "SR6013" && line.message.contains("`unused`"))
        );
        assert!(!root.join("subrosa.toml").exists());
        let patch = files["subrosa.toml"]
            .split("[patch]\n")
            .nth(1)
            .unwrap()
            .split("\n[")
            .next()
            .unwrap();
        let extra = if collision {
            "core = { path = \"core\", from = \"crates-io\", domain = \"default\" }\n"
        } else {
            ""
        };
        assert_eq!(
            patch,
            format!(
                "renamed = {{ path = \"core\", package = \"core\", from = \"corp\", domain = \"default\" }}\n\
             unused = {{ git = \"https://example.com/unused\", rev = \"0123456789012345678901234567890123456789\", from = \"corp\", domain = \"default\" }}\n{extra}"
            )
        );
        assert!(files["a/subrosa.toml"].contains("core = { member = \"core\", version = \"0.1\" }"));
    }
}

/// Contract: legacy replacements retain their package, full version, and source.
/// Native patches report their changed resolution rule. Named registry indexes and git references constrain member
/// binding. Catches ignored source qualifiers, registry protocols, and replacement versions during verification.
/// Oracle: Cargo's package-ID grammar and replacement rule. A replacement keeps the selected name and version.
/// Sparse and git source kinds stay distinct. The native declarations follow the native manifest and the Cargo table,
/// by hand.
#[test]
fn legacy_replacements_keep_their_selected_package() {
    let root = crate::scratch::Scratch::new("import-replace").unwrap();
    let manifest = "[workspace]\nmembers = [\"a\", \"b\", \"c\", \"d\", \"e\", \"f\", \"g\"]\nresolver = \"2\"\n\n\
        [replace]\n\
        \"sparse+https://corp.example/index/#b@1.0.0\" = { path = \"b\" }\n\
        \"git+https://example.com/c?branch=topic#c:2.0.0\" = { path = \"c\" }\n\
        \"d:3.0.0\" = { path = \"d\" }\n\
        \"e@1.0.0\" = { path = \"e\" }\n\
        \"git+https://example.com/f?branch=topic#f@1.0.0\" = { path = \"f\" }\n\
        \"registry+https://corp.example/index/#g@1.0.0\" = { path = \"g\" }\n";
    let dependencies = "\n[dependencies]\n\
        b = { version = \"1\", registry = \"corp\" }\n\
        c = { version = \"2\", git = \"https://example.com/c\", branch = \"topic\" }\n\
        d = { version = \"3\", registry = \"other\" }\ne = \"2\"\n\
        f = { version = \"1\", git = \"https://example.com/f\", tag = \"v1\" }\n\
        g = { version = \"1\", registry = \"corp\" }\n";
    for (file, text) in [
        ("Cargo.toml", manifest),
        (
            ".cargo/config.toml",
            "[registries.corp]\nindex = \"sparse+https://corp.example/index/\"\n\n[registries.other]\nindex = \"sparse+https://other.example/index/\"\n",
        ),
    ] {
        fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
        fs::write(root.join(file), text).unwrap();
    }
    for (name, version) in [
        ("a", "0.1.0"),
        ("b", "1.0.0"),
        ("c", "2.0.0"),
        ("d", "3.0.0"),
        ("e", "1.0.0"),
        ("f", "1.0.0"),
        ("g", "1.0.0"),
    ] {
        let text = format!(
            "[package]\nname = {name:?}\nversion = {version:?}\nedition = \"2021\"\npublish = false\n{}",
            if name == "a" { dependencies } else { "" }
        );
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        fs::write(root.join(name).join("Cargo.toml"), text).unwrap();
        fs::write(root.join(name).join("src/lib.rs"), "").unwrap();
    }
    let set = [("index", ""), ("dist", ""), ("offline", "true")].map(|(key, value)| (key.to_owned(), value.to_owned()));
    let (imported, files) = proposals(&root, &Default::default(), &set).unwrap();
    let lines: Vec<_> = report(&imported, &root)
        .into_iter()
        .filter(|line| line.message.contains("`replace`") || line.code == "SR3005")
        .map(|line| (line.code, line.message.as_str(), line.notes.join("\n")))
        .collect();
    assert_eq!(
        lines,
        [(
            "SR3004",
            "Cargo.toml: `replace` is not imported as written",
            "a root `[patch]` participates in resolution. A legacy replacement only changes the source of one selected version"
                .to_owned()
        )]
    );
    let native = files["subrosa.toml"].clone();
    let patches = native.split("[patch]\n").nth(1).unwrap().split("\n[").next().unwrap();
    assert_eq!(
        patches,
        "b = { path = \"b\" }\nc = { path = \"c\" }\nd = { path = \"d\" }\ne = { path = \"e\" }\nf = { path = \"f\" }\ng = { path = \"g\" }\n"
    );
    let member = &files["a/subrosa.toml"];
    assert_eq!(
        member.split("[deps]\n").nth(1).unwrap(),
        "b = { member = \"b\", version = \"1\" }\nc = { member = \"c\", version = \"2\" }\nd = { member = \"d\", version = \"3\" }\ne = { version = \"2\", registry = \"crates-io\" }\nf = { version = \"1\", git = \"https://example.com/f\", tag = \"v1\" }\ng = { version = \"1\", registry = \"corp\" }\n"
    );
}

/// Contract: subrosa owns `unused_crate_dependencies`, so the import
/// names each crate attribute of the library, binary, and example of a member that names that lint (SR4018). SR4018 is
/// a native facility, so its lines go by file. A byte that is no UTF-8 after the prelude hides no line. Catches a crate
/// root that the import does not read or reads as empty, a lost file name or help, and a line of no class in the order
/// of the crates. The reader of the crate prelude has its own cases in `format::rustc`. Oracle: the fixture by hand.
#[test]
fn the_import_names_each_attribute_of_the_owned_lint() {
    let root = crate::scratch::Scratch::new("import-owned-lint").unwrap();
    for (path, text) in [
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n",
        ),
        ("src/lib.rs", "#![deny(unused_crate_dependencies)]\n\npub fn f() {}\n"),
        (
            "examples/demo.rs",
            "#![allow(unused_crate_dependencies)]\n\nfn main() {}\n",
        ),
    ] {
        fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        fs::write(root.join(path), text).unwrap();
    }
    // The byte 0xFF is no UTF-8.
    let main = b"#![cfg_attr(test, expect(unused_crate_dependencies))]\n\n// \xff\nfn main() {}\n";
    fs::write(root.join("src/main.rs"), main).unwrap();
    let imported = Runtime::new().unwrap().run(async |runtime| {
        let set = [("index".to_owned(), String::new()), ("dist".to_owned(), String::new())];
        super::import(runtime, &root, &Default::default(), &set).await.unwrap()
    });
    let lines: Vec<(&str, String, Vec<String>)> = (report(&imported, &root).into_iter())
        .map(|line| (line.code, line.message.clone(), line.help.clone()))
        .collect();
    let owned = |file: &str, attribute: &str| {
        (
            "SR4018",
            format!(
                "{file}: `{attribute}` names `unused_crate_dependencies`, which subrosa checks once for each package"
            ),
            vec!["remove the attribute, then set the level of the lint in `[lints]`".to_owned()],
        )
    };
    assert_eq!(
        lines,
        [
            owned("examples/demo.rs", "#![allow(unused_crate_dependencies)]"),
            owned("src/lib.rs", "#![deny(unused_crate_dependencies)]"),
            owned("src/main.rs", "#![cfg_attr(test, expect(unused_crate_dependencies))]"),
        ]
    );
}

/// Contract: `sr import` writes a crate of kind `ui` for each trybuild test of a test crate that
/// converts. Such a test has statements and attributes that the import reads, and each of its calls converts. The `ui`
/// crate names the test in `replaces`, with the native name of its crate. The crate keeps `test = true`, so another
/// test beside it stays (darling). Each trybuild test is one `TestCases`, so it is one `ui` crate: a test with a pass
/// case and one with none are two. The `cfg` of a call becomes the `when` of its pattern, of any condition. The
/// `#![cfg]` of the crate and the `cfg` of the test become the `when` of the set. Where they test features alone, they
/// become its `requires`. A gate of rustversion becomes a `when` too. An `ignore` of a test becomes the `ignore` of the
/// set, also under a `cfg_attr` or an `attr` of rustversion. A `**` of a pattern stays. Each converted test is a SR3004
/// line. A test that stays gets one SR3011 line, which names each cause after the file and the line that the team
/// changes. Its help says that `sr test` runs the test as `cargo test` does. The causes here:
/// - a call that names no file, and patterns that name no file;
/// - an attribute of the test or of its module that a `ui` crate cannot hold;
/// - a statement of another form (sqlx), also a call with a pattern of `format!`;
/// - a file of an earlier call of the other kind, or of an earlier call with no `*`: trybuild 1.0.122 (`src/expand.rs`,
///   `insert`) gives a file of an earlier glob the kind of the later call, and makes a second case of a file of an
///   earlier path. A file of an earlier glob of the same kind converts (tokio);
/// - a second test of the name in the file, or in the library of the name of the crate (SR1035).
///
/// A test crate with `test = false` converts no test, because `cargo test` runs none. The census line of trybuild goes
/// only for a package whose each use of trybuild converts. A kept test keeps it. A source that names trybuild outside
/// each converted test keeps it too, and the line names the first such place. Here that is a unit test of a library, a
/// test of another attribute, and a test crate with `test = false`. The path `./tests/dot.rs` of a converted root is
/// the file `tests/dot.rs` of the walk. The verification load passes. Catches a cause with no line, a call converted
/// with no condition of its `cfg`, and a condition of `any` or `not` that does not convert. Also catches a test of no
/// pass case that a merge with another test builds, and a gate or an ignore of rustversion or of miri that does not
/// carry over. Also catches a date of a nightly that does not carry over, a crate whose other test stops running, and a
/// `ui` crate that names no test or the Cargo name of a renamed crate. Also catches one of two tests of a name that
/// converts, a kept test with no line, and a census line that goes while a use of trybuild stays. Also catches a case
/// of the kind of the earlier call, a case that trybuild runs two times, a `replaces` that names a test of two crates,
/// a converted test that `cargo test` does not run, a converted root that the walk reads, and a case in `tests/` that
/// the verification compares as a crate of Cargo (SR3005). Oracle: by hand from the test crates of the corpus: tokio
/// `tests-build/tests/macros.rs` at c0c77a7a, tracing-attributes `tests/ui.rs` at a3d8b7fd, serde_json
/// `tests/compiletest.rs` at 8c535a26, pin-project `tests/compiletest.rs` at a6338dce, polars
/// `pyo3-polars/pyo3-polars-derive/tests/run.rs` at rs-0.55.2, and the shape of darling `tests/compiletests.rs`, each
/// cut down.
#[test]
fn the_import_writes_a_ui_crate_for_each_trybuild_test_that_it_reads() {
    let root = crate::scratch::Scratch::new("import-trybuild").unwrap();
    let member = |name: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n\
             [features]\nfull = []\nrt = []\n\n[dev-dependencies]\ntrybuild = \"1\"\n"
        )
    };
    let macros = "#[test]\n#[cfg_attr(miri, ignore)]\nfn compile_fail_full() {\n    let t = trybuild::TestCases::new();\n    \
                  #[cfg(feature = \"full\")]\n    t.pass(\"tests/pass/run.rs\");\n    \
                  #[cfg(any(feature = \"full\", feature = \"rt\"))]\n    t.compile_fail(\"tests/fail/*.rs\");\n    \
                  #[cfg(all(feature = \"rt\", not(feature = \"full\")))]\n    t.compile_fail(\"tests/fail/core.rs\");\n    \
                  drop(t);\n}\n";
    let ui = "#[rustversion::stable]\n#[test]\nfn pass() {\n    let t = trybuild::TestCases::new();\n    \
              t.pass(\"tests/ui/pass/*.rs\");\n}\n\n#[test]\nfn compile_fail() {\n    \
              let t = trybuild::TestCases::new();\n    t.compile_fail(\"tests/ui/fail/*.rs\");\n}\n";
    let compiletest = "#![cfg(not(miri))]\n\n#[rustversion::attr(not(since(2026-01-01)), ignore = \"requires nightly\")]\n\
                       #[cfg(feature = \"full\")]\n#[test]\nfn ui() {\n    let t = trybuild::TestCases::new();\n    \
                       t.compile_fail(\"tests/ui/**/*.rs\");\n}\n";
    let mixed = "#[test]\nfn compile_fail_full() {\n    let t = trybuild::TestCases::new();\n    \
                 t.compile_fail(\"tests/fail/*.rs\");\n    t.compile_fail(\"tests/none/x.rs\");\n}\n";
    let dated = "#[rustversion::nightly(2026-13-01)]\n#[test]\nfn dated() {\n    let t = trybuild::TestCases::new();\n    \
                 t.compile_fail(\"tests/fail/*.rs\");\n}\n";
    let other = "#[test]\nfn ui() {\n    let t = trybuild::TestCases::new();\n    t.compile_fail(\"tests/fail/*.rs\");\n}\n\n\
                 #[test]\nfn guard() {}\n";
    let statement = "#[test]\nfn ui() {\n    let t = trybuild::TestCases::new();\n    if cfg!(feature = \"full\") {\n        \
                     t.compile_fail(\"tests/fail/*.rs\");\n    }\n}\n";
    let formatted = "#[test]\nfn ui() {\n    let t = trybuild::TestCases::new();\n    \
                     t.compile_fail(&format!(\"tests/{dir}/fail/*.rs\", dir = \"one\"));\n}\n";
    let trybuild =
        |pattern: &str| format!("    let t = trybuild::TestCases::new();\n    t.compile_fail(\"{pattern}\");\n");
    let empty = format!("#[test]\nfn ui() {{\n{}}}\n", trybuild("tests/empty/*.rs"));
    let moduled = format!(
        "#[doc(hidden)]\nmod tests {{\n    #[test]\n    fn ui() {{\n    {}    }}\n}}\n",
        trybuild("tests/fail/*.rs").replace("\n    ", "\n        ")
    );
    let same = format!(
        "#[cfg(feature = \"full\")]\n#[test]\nfn ui() {{\n{}}}\n\n#[cfg(not(feature = \"full\"))]\n#[test]\nfn ui() {{\n{}}}\n",
        trybuild("tests/same/*.rs"),
        trybuild("tests/same/*.rs")
    );
    let twice = "#[test]\nfn ui() {\n    let t = trybuild::TestCases::new();\n    t.compile_fail(\"tests/twice/*.rs\");\n    \
                 t.pass(\"tests/twice/ok.rs\");\n}\n";
    let again = "#[test]\nfn ui() {\n    let t = trybuild::TestCases::new();\n    t.pass(\"tests/again/a.rs\");\n    \
                 t.pass(\"tests/again/*.rs\");\n}\n";
    let one = |name: &str, pattern: &str| format!("#[test]\nfn {name}() {{\n{}}}\n", trybuild(pattern));
    let renamed = format!(
        "#[test]\nfn ui() {{\n{}}}\n\n#[rustversion::attr(nightly, test)]\nfn nightly() {{\n    \
         trybuild::TestCases::new().compile_fail(\"tests/nightly/*.rs\");\n}}\n",
        trybuild("tests/fail/*.rs")
    );
    for (path, text) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\", \"b\", \"c\", \"d\", \"e\"]\nresolver = \"2\"\n",
        ),
        ("a/Cargo.toml", &member("a")),
        ("a/src/lib.rs", ""),
        ("a/tests/macros.rs", macros),
        ("a/tests/ui.rs", ui),
        ("a/tests/plain.rs", "#[test]\nfn plain() {}\n"),
        ("a/tests/pass/run.rs", "fn main() {}\n"),
        ("a/tests/fail/mismatch.rs", "fn main() {}\n"),
        ("a/tests/fail/core.rs", "fn main() {}\n"),
        ("a/tests/ui/pass/shadow.rs", "fn main() {}\n"),
        ("a/tests/ui/fail/missing.rs", "fn main() {}\n"),
        ("b/Cargo.toml", &member("b")),
        // The library and the test crate `b` both hold a test `twin`.
        ("b/src/lib.rs", "#[test]\nfn twin() {}\n"),
        ("b/tests/b.rs", &one("twin", "tests/twin/*.rs")),
        ("b/tests/twin/a.rs", "fn main() {}\n"),
        ("b/tests/twice.rs", twice),
        ("b/tests/again.rs", again),
        ("b/tests/again/a.rs", "fn main() {}\n"),
        ("b/tests/twice/ok.rs", "fn main() {}\n"),
        ("b/tests/compiletest.rs", compiletest),
        ("b/tests/mixed.rs", mixed),
        ("b/tests/dated.rs", dated),
        ("b/tests/other.rs", other),
        ("b/tests/statement.rs", statement),
        ("b/tests/formatted.rs", formatted),
        ("b/tests/empty.rs", &empty),
        ("b/tests/moduled.rs", &moduled),
        ("b/tests/same.rs", &same),
        ("b/tests/same/a.rs", "fn main() {}\n"),
        ("b/tests/plain.rs", "#[test]\nfn plain() {}\n"),
        ("b/tests/ui/missing.rs", "fn main() {}\n"),
        ("b/tests/ui/deep/missing.rs", "fn main() {}\n"),
        ("b/tests/fail/core.rs", "fn main() {}\n"),
        ("c/Cargo.toml", &member("c")),
        (
            "c/src/lib.rs",
            "#[cfg(test)]\nmod tests {\n    #[test]\n    fn ui() {\n        \
                          trybuild::TestCases::new().compile_fail(\"tests/ui/*.rs\");\n    }\n}\n",
        ),
        // The library and the test crate share the name `d`. Their settings belong to separate tables.
        (
            "d/Cargo.toml",
            &format!(
                "{}\n[lib]\ndoctest = false\n\n[[test]]\nname = \"d\"\npath = \"tests/it.rs\"\n",
                member("d")
            ),
        ),
        ("d/src/lib.rs", ""),
        ("d/tests/it.rs", &renamed),
        ("d/tests/fail/a.rs", "fn main() {}\n"),
        (
            "e/Cargo.toml",
            &format!(
                "{}\n[[test]]\nname = \"dot\"\npath = \"./tests/dot.rs\"\n\n\
                 [[test]]\nname = \"off\"\npath = \"tests/off.rs\"\ntest = false\n",
                member("e")
            ),
        ),
        ("e/src/lib.rs", ""),
        ("e/tests/dot.rs", &one("ui", "tests/fail/*.rs")),
        ("e/tests/fail/a.rs", "fn main() {}\n"),
        ("e/tests/off.rs", &one("ui", "tests/off/*.rs")),
        ("e/tests/off/a.rs", "fn main() {}\n"),
        // The case is a file of `tests/`, so Cargo builds it as a test too (polars `pyo3-polars-derive`).
        (
            "e/tests/run.rs",
            "#[test]\nfn ui() {\n    let t = trybuild::TestCases::new();\n    t.pass(\"tests/case.rs\");\n}\n",
        ),
        ("e/tests/case.rs", "fn main() {}\n"),
    ] {
        fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        fs::write(root.join(path), text).unwrap();
    }
    let set = [("index", ""), ("dist", "")].map(|(key, value)| (key.to_owned(), value.to_owned()));
    let (imported, files) = proposals(&root, &Default::default(), &set).unwrap();
    // Each line but that of the lock, which needs the index: its code, its message, and its notes.
    let lines: Vec<String> = (imported.report.iter())
        .filter(|line| line.code != "SR6006")
        .map(|line| {
            [line.code, &line.message]
                .into_iter()
                .chain(line.notes.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .collect();
    let [a, b, d] = ["a", "b", "d"].map(|member| files[&format!("{member}/subrosa.toml")].clone());
    fs::remove_dir_all(&root).unwrap_or_default();
    let tail = "is not imported as written";
    let converted = |file: &str, test: &str, set: &str| {
        format!(
            "SR3004 | {file}: the trybuild test `{test}` {tail} | the crate `{set}` of kind `ui` replaces the test. \
             `sr test` compiles each case of `{set}` as a unit of the plan. `cargo test` still runs the test"
        )
    };
    let layout = |member: &str| {
        format!(
            "SR3010 | {member}/Cargo.toml: the test layout of `{member}` {tail} | run `sr fix` to remove \
             `test-layout` and combine compatible tests in `tests/main.rs` | subrosa removes the legacy form \
             `test-layout = \"cargo\"` one year after v1"
        )
    };
    let kept = |krate: &str, test: &str, why: &str| {
        format!(
            "SR3011 | b/tests/{krate}.rs: the trybuild test `{test}` of `{krate}` stays a test that runs Cargo | {why}"
        )
    };
    let census = |member: &str, note: &str| {
        format!(
            "SR3011 | {member}/Cargo.toml: a test runs Cargo through `dev-dependencies.trybuild` | {note}it builds each \
             case with `cargo --offline`, so each dependency comes from the cache of Cargo | subrosa gives a test the \
             `cargo` of the locked toolchain as `CARGO` and first in `PATH`, which reads the Cargo files"
        )
    };
    let found = |place: &str| format!("`{place}` names trybuild | ");
    let statement = |krate: &str| {
        format!(
            "b/tests/{krate}.rs:4: the test `ui` holds a statement other than a call of `compile_fail` or `pass` with a \
             string"
        )
    };
    let expected = [
        layout("a"),
        census("b", ""),
        layout("b"),
        kept(
            "again",
            "ui",
            "b/tests/again.rs:5: the case `tests/again/*.rs`: its file `tests/again/a.rs` is also a file of the call \
             `pass(\"tests/again/a.rs\")` of line 4",
        ),
        kept(
            "b",
            "twin",
            "b/tests/b.rs:2: the crates `b` of `b/src/lib.rs` and `b/tests/b.rs` each hold a test `twin`",
        ),
        kept(
            "dated",
            "dated",
            "b/tests/dated.rs:3: the test `dated` has `#[rustversion::nightly(2026-13-01)]`, which a crate of kind `ui` \
             cannot hold",
        ),
        kept(
            "empty",
            "ui",
            "b/tests/empty.rs:2: the patterns of the test `ui` name no file",
        ),
        kept("formatted", "ui", &statement("formatted")),
        kept(
            "mixed",
            "compile_fail_full",
            "b/tests/mixed.rs:5: the case `tests/none/x.rs`: it names no file",
        ),
        kept(
            "moduled",
            "tests::ui",
            "b/tests/moduled.rs:4: a module of the test `tests::ui` has `#[doc(hidden)]`, which a crate of kind `ui` \
             cannot hold",
        ),
        kept(
            "same",
            "ui",
            "b/tests/same.rs:3: two tests of the crate have the name `ui`",
        ),
        kept(
            "same",
            "ui",
            "b/tests/same.rs:10: two tests of the crate have the name `ui`",
        ),
        kept("statement", "ui", &statement("statement")),
        kept(
            "twice",
            "ui",
            "b/tests/twice.rs:5: the case `tests/twice/ok.rs`: its file `tests/twice/ok.rs` is also a file of the call \
             `compile_fail(\"tests/twice/*.rs\")` of line 4",
        ),
        census("c", &found("c/src/lib.rs:5")),
        census("d", &found("d/tests/it.rs:8")),
        census("e", &found("e/tests/off.rs:3")),
        layout("e"),
        format!(
            "SR3004 | Cargo.toml: `workspace.resolver` {tail} | native feature unification replaces the resolver of Cargo"
        ),
        converted("a/tests/macros.rs", "compile_fail_full", "macros-ui"),
        converted("a/tests/ui.rs", "compile_fail", "ui-ui-2"),
        converted("a/tests/ui.rs", "pass", "ui-ui"),
        converted("b/tests/compiletest.rs", "ui", "compiletest-ui"),
        converted("b/tests/other.rs", "ui", "other-ui"),
        converted("d/tests/it.rs", "ui", "d-ui"),
        converted("e/tests/dot.rs", "ui", "dot-ui"),
        converted("e/tests/run.rs", "ui", "run-ui"),
    ];
    // Each crate of a converted test keeps `test = true`, so it takes no table of its own.
    let a_crates = "\n[test-deps]\ntrybuild = \"1\"\n\n[features]\nfull = []\nrt = []\n\n\
                    [crates.macros-ui]\nkind = \"ui\"\nfail = [{ path = \"tests/fail/*.rs\", when = \
                    \"cfg(any(feature = \\\"full\\\", feature = \\\"rt\\\"))\" }, { path = \"tests/fail/core.rs\", when = \
                    \"cfg(all(feature = \\\"rt\\\", not(feature = \\\"full\\\")))\" }]\npass = [{ path = \
                    \"tests/pass/run.rs\", when = \"cfg(feature = \\\"full\\\")\" }]\nignore = \"cfg(miri)\"\n\
                    replaces = { crate = \"macros\", test = \"compile_fail_full\" }\n\n\
                    [crates.ui-ui]\nkind = \"ui\"\npass = [\"tests/ui/pass/*.rs\"]\n\
                    when = \"cfg(rustversion = \\\"stable\\\")\"\nreplaces = { crate = \"ui\", test = \"pass\" }\n\n\
                    [crates.ui-ui-2]\nkind = \"ui\"\nfail = [\"tests/ui/fail/*.rs\"]\n\
                    replaces = { crate = \"ui\", test = \"compile_fail\" }\n";
    let b_crates = "\n[features]\nfull = []\nrt = []\n\n[crates.compiletest-ui]\nkind = \"ui\"\n\
                    fail = [\"tests/ui/**/*.rs\"]\nrequires = [\"full\"]\nwhen = \"cfg(not(miri))\"\n\
                    ignore = \"cfg(not(rustversion = \\\"since(2026-01-01)\\\"))\"\n\
                    replaces = { crate = \"compiletest\", test = \"ui\" }\n\n\
                    [crates.other-ui]\nkind = \"ui\"\nfail = [\"tests/fail/*.rs\"]\nreplaces = { crate = \"other\", test = \"ui\" }\n";
    let d_crates =
        "\n[crates.d-ui]\nkind = \"ui\"\nfail = [\"tests/fail/*.rs\"]\nreplaces = { crate = \"d\", test = \"ui\" }\n";
    let helps: Vec<Vec<String>> = (imported.report.iter())
        .filter(|line| line.code == "SR3011" && line.message.contains("trybuild test"))
        .map(|line| line.help.clone())
        .collect();
    let help = "`sr test` runs the test as `cargo test` does. Remove the cause of each note. Then a crate of kind `ui` \
                with `replaces` can run its cases in its place";
    assert_eq!(
        (
            lines,
            a.ends_with(a_crates),
            b.ends_with(b_crates),
            d.ends_with(d_crates),
            helps
        ),
        (expected.to_vec(), true, true, true, vec![vec![help.to_owned()]; 11]),
        "{a}{b}{d}"
    );
}

/// Contract: trybuild skips a case whose name is not UTF-8 in silence, and a crate of
/// kind `ui` refuses it (SR5067). So the import keeps a trybuild test whose pattern takes such a file as a test that
/// runs Cargo, and its SR3011 line names the file. Catches a converted `ui` crate whose cases leave the file out, so it
/// never runs, and a converted crate that each load refuses. Oracle: the fixture by hand. The name holds the byte 0xFF
/// on Unix, and a lone surrogate on Windows, which shows as U+FFFD. APFS refuses such a name with error 92 (`EILSEQ`),
/// so there the case proves that refusal of the file system and ends. The Linux and Windows lanes run the whole case.
#[test]
fn the_import_keeps_a_trybuild_test_that_takes_a_file_whose_name_is_not_utf8() {
    let root = crate::scratch::Scratch::new("import-trybuild-bytes").unwrap();
    fs::create_dir_all(root.join("a/tests/ui")).unwrap();
    #[cfg(unix)]
    let odd: std::ffi::OsString = std::os::unix::ffi::OsStringExt::from_vec(vec![0xff]);
    #[cfg(windows)]
    let odd: std::ffi::OsString = std::os::windows::ffi::OsStringExt::from_wide(&[0xd800]);
    let made = fs::write(root.join("a/tests/ui").join(odd).with_extension("rs"), "fn main() {}\n");
    if cfg!(target_os = "macos") {
        fs::remove_dir_all(&root).unwrap_or_default();
        assert_eq!(
            made.unwrap_err().raw_os_error(),
            Some(92),
            "APFS refuses each name that is not UTF-8"
        );
        return;
    }
    made.unwrap();
    let ui = "#[test]\nfn ui() {\n    let t = trybuild::TestCases::new();\n    t.compile_fail(\"tests/ui/*.rs\");\n}\n";
    for (path, text) in [
        ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\nresolver = \"2\"\n"),
        (
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n\
             [dev-dependencies]\ntrybuild = \"1\"\n",
        ),
        ("a/src/lib.rs", ""),
        ("a/tests/ui.rs", ui),
        ("a/tests/ui/a.rs", "fn main() {}\n"),
    ] {
        fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        fs::write(root.join(path), text).unwrap();
    }
    let set = [("index", ""), ("dist", "")].map(|(key, value)| (key.to_owned(), value.to_owned()));
    let imported = Runtime::new()
        .unwrap()
        .run(async |runtime| super::import(runtime, &root, &Default::default(), &set).await)
        .unwrap();
    fs::remove_dir_all(&root).unwrap_or_default();
    let kept: Vec<String> = (imported.report.iter())
        .filter(|line| line.code == "SR3011" && line.message.contains("the trybuild test"))
        .map(|line| {
            [&line.message]
                .into_iter()
                .chain(&line.notes)
                .cloned()
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .collect();
    assert_eq!(
        kept,
        [
            "a/tests/ui.rs: the trybuild test `ui` of `ui` stays a test that runs Cargo | a/tests/ui.rs:4: the case \
             `tests/ui/*.rs`: it takes `tests/ui/\u{FFFD}.rs`, whose name is not UTF-8"
        ]
    );
}

/// A build script sets the cfg that controls the trybuild test of proc-macro-error.
/// Conversion would select the cases before the build script sets their condition.
/// The fixture names the cfg and its source line. The report explains why the test must keep Cargo.
#[test]
fn the_import_keeps_a_trybuild_test_whose_condition_only_a_build_script_sets() {
    let root = crate::scratch::Scratch::new("trybuild-cfg").unwrap();
    write_files(
        &root,
        &[
            (
                "Cargo.toml",
                "[package]\nname='a'\nversion='0.1.0'\nedition='2021'\n[dev-dependencies]\ntrybuild='1'\n",
            ),
            (
                "build.rs",
                r#"fn main() { println!("cargo:rustc-cfg=skip_ui_tests"); }"#,
            ),
            ("src/lib.rs", ""),
            (
                "tests/ui.rs",
                "#[cfg_attr(skip_ui_tests, ignore)]\n#[test]\nfn ui() {\n    let t = trybuild::TestCases::new();\n    t.compile_fail(\"tests/ui/*.rs\");\n}\n",
            ),
            ("tests/ui/a.rs", "fn main() {}\n"),
        ],
    );
    let (imported, files) = proposed(&root);
    let kept = imported
        .report
        .iter()
        .find(|line| line.code == "SR3011" && line.message.contains("the trybuild test"))
        .unwrap();
    assert_eq!(
        kept.message,
        "tests/ui.rs: the trybuild test `ui` of `ui` stays a test that runs Cargo"
    );
    assert_eq!(
        kept.notes,
        ["tests/ui.rs:3: the plan cannot determine cfg `skip_ui_tests` before it selects the cases"]
    );
    assert!(!files["subrosa.toml"].contains("kind = \"ui\""));
}

/// Cargo skips a target with a missing required feature. Import must keep its other discovered targets.
/// Bytemuck also extends the checked values of target_arch. Losing that value makes its deny lint fail.
/// The fixture defines `spirv` and two examples. The resulting manifest keeps `kept` and omits the example with
/// absent features.
#[test]
fn an_import_keeps_checked_values_and_skips_only_an_unbuildable_target() {
    let root = crate::scratch::Scratch::new("cargo-targets").unwrap();
    write_files(
        &root,
        &[
            (
                "Cargo.toml",
                r#"[package]
name = "app"
version = "0.1.0"
edition = "2021"
publish = false
default-run = "missing_bin"

[[bin]]
name = "missing_bin"
required-features = ["absent"]

[[example]]
name = "bucket"
required-features = ["absent"]

[lints.rust]
unexpected_cfgs = { level = "deny", check-cfg = ['cfg(target_arch, values("spirv"))'] }
"#,
            ),
            ("src/lib.rs", ""),
            ("src/bin/missing_bin.rs", "fn main() {}"),
            ("examples/bucket.rs", "compile_error!(\"unreachable\");"),
            ("examples/kept.rs", "fn main() {}"),
        ],
    );
    let result = import_at(&root).unwrap();
    let found = report_lines(&result, &root)
        .into_iter()
        .filter(|(code, _)| *code != "SR6006")
        .collect::<Vec<_>>();
    assert_eq!(
        found,
        [
            conversion("SR3004", "Cargo.toml: `package.default-run`"),
            conversion("SR3004", "Cargo.toml: the `bin` target `missing_bin`"),
            conversion("SR3004", "Cargo.toml: the `example` target `bucket`"),
        ]
    );
    let text = fs::read_to_string(root.join("subrosa.toml")).unwrap();
    assert!(text.contains("target_arch = [\"spirv\"]"), "{text}");
    assert!(text.contains("path = \"examples/kept.rs\""), "{text}");
    assert!(!text.contains("bucket") && !text.contains("default-run"), "{text}");
}

/// Contract (`sr import`): the ignore lists of cargo-machete, cargo-udeps, and cargo-shear in the
/// `[package.metadata]` of a member become one entry of `[[policy.allow.unused-dependencies]]` in the root manifest,
/// with each name that a dependency entry of the member on another package holds, once. The reason starts with
/// `imported` and names each tool and the manifest. A name of no such entry stays out, because it would be stale at
/// once (SR4025), also a dependency of the member on itself. The `ignored` list of cargo-machete and cargo-shear in
/// `[workspace.metadata]` covers each member, and its table gets a SR3004 line. cargo-udeps reads no such list. Each
/// table of `[workspace.metadata]` goes into the root manifest as written. The native
/// project loads.
/// Catches a lost list, also one of the workspace, an alias of no entry or of a dependency on itself, an alias twice, a
/// list of the workspace that the tool does not read, a reason that does not name its source, and a table of
/// `[workspace.metadata]` that the import drops.
/// Oracle: the fixture by hand, and the documented keys of each tool: `ignored` of cargo-machete and cargo-shear in
/// `[package.metadata]` and `[workspace.metadata]`, and `ignore.normal`, `ignore.development`, and `ignore.build` of
/// cargo-udeps in `[package.metadata]`.
#[test]
fn the_import_keeps_each_ignore_list_of_unused_dependencies() {
    let root = crate::scratch::Scratch::new("import-ignored").unwrap();
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n")
    };
    let sink = format!(
        "{}\n[dependencies]\npool = {{ path = \"../pool\" }}\n\n[dev-dependencies]\nprobe = {{ path = \"../probe\" }}\n\
         sink = {{ path = \".\" }}\n\n\
         [package.metadata.cargo-machete]\nignored = [\"pool\", \"absent\"]\n\n\
         [package.metadata.cargo-udeps.ignore]\ndevelopment = [\"probe\", \"sink\"]\n\n\
         [package.metadata.cargo-shear]\nignored = [\"pool\"]\n",
        package("sink")
    );
    let pool = format!(
        "{}\n[package.metadata.cargo-machete]\nignored = [\"absent\"]\n",
        package("pool")
    );
    for (path, text) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"sink\", \"pool\", \"probe\"]\nresolver = \"2\"\n\n\
             [workspace.metadata.cargo-shear]\nignored = [\"pool\"]\n\n\
             [workspace.metadata.cargo-udeps.ignore]\nnormal = [\"pool\"]\n"
                .to_owned(),
        ),
        ("sink/Cargo.toml", sink),
        ("pool/Cargo.toml", pool),
        (
            "probe/Cargo.toml",
            format!(
                "{}\n[dependencies]\npool = {{ path = \"../pool\" }}\n",
                package("probe")
            ),
        ),
        ("sink/src/lib.rs", String::new()),
        ("pool/src/lib.rs", String::new()),
        ("probe/src/lib.rs", String::new()),
    ] {
        fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        fs::write(root.join(path), text).unwrap();
    }
    let imported = Runtime::new().unwrap().run(async |runtime| {
        let set = [("index".to_owned(), String::new()), ("dist".to_owned(), String::new())];
        super::import(runtime, &root, &Default::default(), &set).await.unwrap()
    });
    let errors: Vec<&Diagnostic> = (report(&imported, &root).into_iter())
        .filter(|line| line.severity == crate::diagnostic::Severity::Error)
        .collect();
    assert_eq!(errors, Vec::<&Diagnostic>::new());
    let tables: Vec<String> = (report(&imported, &root).into_iter())
        .filter(|line| line.message.contains("workspace.metadata"))
        .map(|line| format!("{} {}", line.code, line.message))
        .collect();
    let expected = ["SR3004 Cargo.toml: `workspace.metadata.cargo-shear` is not imported as written"];
    assert_eq!(tables, expected);
    let text = fs::read_to_string(root.join("subrosa.toml")).unwrap();
    let written = "\n[workspace.metadata.cargo-shear]\nignored = [\"pool\"]\n\n\
                   [workspace.metadata.cargo-udeps.ignore]\nnormal = [\"pool\"]\n";
    assert!(text.contains(written), "{text}");
    let entries = "\n[[policy.allow.unused-dependencies]]\npackage = \"probe\"\naliases = [\"pool\"]\nreason = \
                   \"imported: cargo-shear ignore list (Cargo.toml)\"\n\
                   \n[[policy.allow.unused-dependencies]]\npackage = \"sink\"\naliases = [\"pool\", \"probe\"]\nreason = \
                   \"imported: cargo-machete, cargo-udeps, and cargo-shear ignore lists (sink/Cargo.toml, Cargo.toml)\"\n";
    assert!(text.ends_with(entries), "{text}");
    assert_eq!(
        text.matches("[[policy.allow.unused-dependencies]]").count(),
        2,
        "{text}"
    );
}

/// Contract (SR3006): the `path` of a local toolchain in `rust-toolchain.toml` gives the exact
/// line of the machine config file. Its key is the channel of the build role, `stable` when the file names no channel,
/// and its value is the path from the directory of the file, as rustup reads it. Catches a step that keeps a
/// placeholder, a relative path that the machine config file reads from another directory, and a key of no role.
/// Oracle: rustup reads a relative `path` from the directory of the toolchain file, and the build role of a project with
/// no channel is `stable`.
#[test]
fn the_path_of_a_local_toolchain_gives_the_exact_machine_key() {
    let root = crate::scratch::Scratch::new("import-path").unwrap();
    for (path, text) in [
        (
            "Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("src/lib.rs", ""),
        ("rust-toolchain.toml", "[toolchain]\npath = \"toolchains/local\"\n"),
    ] {
        fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        fs::write(root.join(path), text).unwrap();
    }
    let set = [("index", ""), ("dist", ""), ("offline", "true")].map(|(key, value)| (key.to_owned(), value.to_owned()));
    let env = crate::engine::inputs::Variables::default();
    let imported = Runtime::new()
        .unwrap()
        .run(async |runtime| super::import(runtime, &root, &env, &set).await)
        .unwrap();
    let path = crate::format::toml::quote(&root.join("toolchains").join("local").display().to_string());
    let note = format!(
        "it is machine policy, which no project sets: add `toolchains.stable = {path}` to the machine config file"
    );
    let lines: Vec<(&str, &[String])> = (imported.report.iter())
        .filter(|line| line.code == "SR3006")
        .map(|line| (line.message.as_str(), &line.notes[..]))
        .collect();
    fs::remove_dir_all(&root).unwrap_or_default();
    let message = "rust-toolchain.toml: `toolchain.path` is not imported as written";
    assert_eq!(lines, [(message, &[note][..])]);
}

/// Contract: the export set of an import is one
/// revision with a journal, so a kill between two of its renames leaves a set that the next command undoes whole. An
/// import is such a next command: it rolls the set back first (SR1029), with each staged file of the dead command, and
/// then completes. The root manifest of the plan also holds the entries of `[policy.allow] duplicates` that the import
/// appends after its first lock. The line of the recovery comes also with an error, and SR3001 then names both ways
/// out. Catches an import that reads a Cargo file of a cut set as an export (SR3001), one that takes its own entries
/// for an edit of the user (SR3001), one that appends them twice, one that leaves a staged file or the journal, and a
/// recovery that no line names. Oracle: a journal that a kill leaves, and the lock of two
/// majors of `alpha` with its entry, by hand.
#[test]
fn an_import_rolls_back_the_export_set_that_a_kill_cut_short() {
    let scratch = crate::scratch::Scratch::new("import-killed").unwrap();
    let (root, store, registry) = (scratch.join("ws"), scratch.join("store"), scratch.join("registry"));
    let member = |name: &str, major: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [dependencies]\nalpha = \"{major}\"\n"
        )
    };
    let (a, b) = (member("a", "1"), member("b", "2"));
    let team = [
        ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n"),
        ("a/Cargo.toml", a.as_str()),
        ("b/Cargo.toml", b.as_str()),
    ];
    let index: String = ["1.0.0", "2.0.0"]
        .map(|version| {
            format!(
                "{{\"name\":\"alpha\",\"vers\":\"{version}\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\
                 \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
                "7".repeat(64)
            )
        })
        .concat();
    let files = [
        ("a/src/lib.rs", ""),
        ("b/src/lib.rs", ""),
        (
            "../registry/config.json",
            "{\"dl\":\"https://static.crates.io/crates\"}",
        ),
        ("../registry/al/ph/alpha", index.as_str()),
    ];
    write_files(&root, &team);
    write_files(&root, &files);
    let set = [
        ("index", registry.display().to_string()),
        ("dist", String::new()),
        ("store", store.display().to_string()),
    ]
    .map(|(key, value)| (key.to_owned(), value));
    let env = crate::engine::inputs::Variables::default();
    let import = || {
        Runtime::new()
            .unwrap()
            .run(async |runtime| super::import(runtime, &root, &env, &set).await)
    };
    import().unwrap();
    let allowed =
        "\n[[policy.allow.duplicates]]\npackage = \"alpha\"\nbuckets = [\"1\", \"2\"]\nreason = \"imported\"\n";
    let manifest = fs::read_to_string(root.join("subrosa.toml")).unwrap();
    assert!(manifest.ends_with(allowed), "{manifest}");
    let exports = team.map(|(path, _)| fs::read_to_string(root.join(path)).unwrap());
    let state = store.join("state").join(crate::store::workspace(&root));
    // A kill between two renames of the set: the root holds its export, and the export of `a` waits staged.
    let kill = || {
        for (path, old) in &team[1..] {
            fs::write(root.join(path), old).unwrap();
        }
        fs::write(root.join("a/Cargo.toml.4242.0"), &exports[1]).unwrap();
        let files = (team.iter().zip(&exports))
            .map(|((path, old), new)| {
                (
                    (*path).to_owned(),
                    Wrote::Bytes(B3::of(new.as_bytes())),
                    Some(old.as_bytes().to_vec()),
                )
            })
            .collect();
        drop(crate::store::journal(&state, &journal(&Journal { process: 4242, files })).unwrap());
    };
    kill();
    let imported = import().unwrap();
    let codes: Vec<&str> = (imported.report.iter()).map(|line| line.code).collect();
    assert!(codes.contains(&"SR1029") && !codes.contains(&"SR3001"), "{codes:?}");
    let held = team.map(|(path, _)| fs::read_to_string(root.join(path)).unwrap());
    let left = (
        fs::read_dir(state.join(crate::store::EDITS)).map_or(0, Iterator::count),
        root.join("a/Cargo.toml.4242.0").exists(),
    );
    assert_eq!(
        (&held, left, &fs::read_to_string(root.join("subrosa.toml")).unwrap()),
        (&exports, (0, false), &manifest)
    );
    // A different grant with the same syntax belongs to the user.
    write_files(&root, &team);
    let edited = manifest.replace("package = \"alpha\"", "package = \"other\"");
    fs::write(root.join("subrosa.toml"), &edited).unwrap();
    let refused = import().unwrap();
    assert!(refused.report.iter().any(|line| line.code == "SR3001"));
    assert_eq!(fs::read_to_string(root.join("subrosa.toml")).unwrap(), edited);
    assert_eq!(fs::read_to_string(root.join("Cargo.toml")).unwrap(), team[0].1);
    fs::write(root.join("subrosa.toml"), &manifest).unwrap();
    fs::write(root.join("Cargo.toml"), &exports[0]).unwrap();
    // An edit of a native file after the kill: the import writes nothing, and its errors name the recovery too.
    kill();
    fs::write(root.join("a/subrosa.toml"), "[package]\nname = \"a\"\n").unwrap();
    let errors = import().unwrap_err();
    let codes: Vec<&str> = errors.iter().map(|error| error.code).collect();
    let helps = (errors.iter().find(|error| error.code == "SR3001")).map(|error| error.help.clone());
    let both = [
        "run `sr export` to keep each `subrosa.toml` and each edit in it",
        "or remove each `subrosa.toml` to import again, which loses each edit in it",
    ];
    assert_eq!(
        (codes, helps),
        (vec!["SR1029", "SR3001"], Some(both.map(str::to_owned).to_vec()))
    );
}

/// Contract: an import changes no build and no file of Cargo. `subrosa.lock` keeps each edge that
/// Cargo bound, also an edge whose requirement matches two compatibility lines. It binds no package that no build
/// reaches, and a line names each such package that leaves. The export keeps that package from the `Cargo.lock` of the
/// project, so the file that the import writes is the file that Cargo wrote, and `cargo --locked` accepts it.
///
/// Cargo locks `macros` here because the enabled feature `fmt` of `clock` names it as `macros?/fmt`, and no feature
/// enables it. So too the edge of `dual` to `base 1`, its renamed `old`, beside its edge to `base 2`. Catches a resolve
/// that binds the edge of `wide` to the line that the root holds, a package that leaves with no line, and an export
/// without the packages that only the lock rule of Cargo needs. Catches an export that keeps no second line of a name
/// of a record. Oracle: the `Cargo.lock` below, which holds what Cargo 1.100 locks for these manifests: the newest
/// version that each requirement matches, and each optional dependency that a weak reference names.
#[test]
fn an_import_keeps_each_edge_and_each_package_that_cargo_locked() {
    let scratch = crate::scratch::Scratch::new("import-edges").unwrap();
    let (root, store, registry) = (scratch.join("ws"), scratch.join("store"), scratch.join("registry"));
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
                    [dependencies]\nbase = \"1\"\nclock = \"1\"\ndual = \"1\"\nwide = \"1\"\n";
    let edge = |name: &str, req: &str, optional: bool| {
        format!(
            "{{\"name\":\"{name}\",\"req\":\"{req}\",\"features\":[],\"optional\":{optional},\
             \"default_features\":true,\"target\":null,\"kind\":\"normal\"}}"
        )
    };
    let sum = |digit: &str| digit.repeat(64);
    let line = |name: &str, version: &str, deps: &str, features: &str, digit: &str| {
        format!(
            "{{\"name\":\"{name}\",\"vers\":\"{version}\",\"deps\":[{deps}],\"cksum\":\"{}\",{features},\
             \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            sum(digit)
        )
    };
    let none = "\"features\":{}";
    let weak = "\"features\":{\"default\":[\"fmt\"]},\"features2\":{\"fmt\":[\"macros?/fmt\"]},\"v\":2";
    let index = [
        (
            "ba/se/base",
            line("base", "1.0.0", "", "\"features\":{\"fmt\":[]}", "1") + &line("base", "2.0.0", "", none, "2"),
        ),
        (
            "du/al/dual",
            line(
                "dual",
                "1.0.0",
                &format!(
                    "{},{{\"name\":\"old\",\"package\":\"base\",\"req\":\"^1\",\"features\":[],\"optional\":true,\
                     \"default_features\":true,\"target\":null,\"kind\":\"normal\"}}",
                    edge("base", "^2", false)
                ),
                "\"features\":{\"default\":[\"fmt\"]},\"features2\":{\"fmt\":[\"old?/fmt\"]},\"v\":2",
                "6",
            ),
        ),
        (
            "cl/oc/clock",
            line("clock", "1.0.0", &edge("macros", "^1", true), weak, "3"),
        ),
        (
            "ma/cr/macros",
            line("macros", "1.0.0", "", "\"features\":{\"fmt\":[]}", "4"),
        ),
        (
            "wi/de/wide",
            line("wide", "1.0.0", &edge("base", ">=1, <3", false), none, "5"),
        ),
    ];
    let package = |name: &str, version: &str, digit: Option<&str>, dependencies: &[&str]| {
        let mut text = format!("\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\n");
        if let Some(digit) = digit {
            text += "source = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
            writeln!(text, "checksum = \"{}\"", sum(digit)).unwrap();
        }
        if !dependencies.is_empty() {
            let listed: Vec<String> = dependencies.iter().map(|dep| format!(" \"{dep}\",\n")).collect();
            writeln!(text, "dependencies = [\n{}]", listed.concat()).unwrap();
        }
        text
    };
    let lock = [
        "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n"
            .to_owned(),
        package("app", "0.1.0", None, &["base 1.0.0", "clock", "dual", "wide"]),
        package("base", "1.0.0", Some("1"), &[]),
        package("base", "2.0.0", Some("2"), &[]),
        package("clock", "1.0.0", Some("3"), &["macros"]),
        package("dual", "1.0.0", Some("6"), &["base 1.0.0", "base 2.0.0"]),
        package("macros", "1.0.0", Some("4"), &[]),
        package("wide", "1.0.0", Some("5"), &["base 2.0.0"]),
    ]
    .concat();
    let files = [
        ("Cargo.toml", manifest),
        ("Cargo.lock", lock.as_str()),
        ("src/lib.rs", ""),
        (
            "../registry/config.json",
            "{\"dl\":\"https://static.crates.io/crates\"}",
        ),
    ];
    let index = index
        .iter()
        .map(|(path, text)| (format!("../registry/{path}"), text.as_str()));
    for (path, text) in (files.iter().map(|(path, text)| ((*path).to_owned(), *text))).chain(index) {
        fs::create_dir_all(root.join(&path).parent().unwrap()).unwrap();
        fs::write(root.join(&path), text).unwrap();
    }
    let set = [
        ("index", registry.display().to_string()),
        ("dist", String::new()),
        ("store", store.display().to_string()),
    ]
    .map(|(key, value)| (key.to_owned(), value));
    let env = crate::engine::inputs::Variables::default();
    let imported = Runtime::new()
        .unwrap()
        .run(async |runtime| super::import(runtime, &root, &env, &set).await)
        .unwrap();
    let native = crate::format::lock::read(&fs::read(root.join("subrosa.lock")).unwrap()).unwrap();
    let crate::format::lock::Read::One(native) = native else {
        panic!("the lock has two sides");
    };
    let records: Vec<(&str, String)> = (native.packages.iter())
        .map(|package| (package.identity.as_str(), package.deps.join(", ")))
        .collect();
    let version = |version: &Option<crate::format::semver::Version>| {
        version.as_ref().map_or_else(|| "none".to_owned(), ToString::to_string)
    };
    let moves: Vec<String> = (imported.resolved.iter().flat_map(|resolved| &resolved.moves))
        .map(|moved| format!("{}: {} to {}", moved.identity, version(&moved.from), version(&moved.to)))
        .collect();
    assert_eq!(
        (records, moves, fs::read_to_string(root.join("Cargo.lock")).unwrap()),
        (
            vec![
                ("base 1", String::new()),
                ("base 2", String::new()),
                ("clock 1", String::new()),
                ("dual 1", "base 2".to_owned()),
                ("wide 1", "base 2".to_owned()),
            ],
            vec!["macros 1: 1.0.0 to none".to_owned()],
            lock
        )
    );
}

/// Contract: an import gives each member the lints that Cargo gives it, and so does the export of the import. The root
/// `[lints]` hold the lints of the root package and cover each member. A member that Cargo gives other lints takes none
/// of the root (`[lints] workspace = false`) and holds its own: one that inherits the workspace lints, one with a table
/// of its own, and one with no table. Catches a lint of the root package that reaches a member. Also catches a member
/// that loses the workspace lints, and an export that gives a member the root lints. Oracle: Cargo gives a package its
/// own `[lints]` table, else the workspace lints with `workspace = true`, else none.
#[test]
fn an_import_gives_each_member_the_lints_that_cargo_gives_it() {
    let scratch = crate::scratch::Scratch::new("import-lints").unwrap();
    let (root, store) = (scratch.join("ws"), scratch.join("store"));
    let package = |name: &str, lints: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{lints}")
    };
    let files = [
        (
            "Cargo.toml",
            package(
                "top",
                "\n[workspace]\nmembers = [\"inherits\", \"own\", \"none\"]\n\n\
                 [workspace.lints.rust]\nunsafe_code = \"deny\"\n\n\
                 [lints.rust]\nunsafe_code = \"deny\"\nmissing_docs = \"warn\"\n",
            ),
        ),
        (
            "inherits/Cargo.toml",
            package("inherits", "\n[lints]\nworkspace = true\n"),
        ),
        (
            "own/Cargo.toml",
            package("own", "\n[lints.rust]\nunused_qualifications = \"warn\"\n"),
        ),
        ("none/Cargo.toml", package("none", "")),
    ];
    for (path, text) in &files {
        let dir = root.join(path).parent().unwrap().join("src");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("lib.rs"), "").unwrap();
        fs::write(root.join(path), text).unwrap();
    }
    let set =
        [("dist", String::new()), ("store", store.display().to_string())].map(|(key, value)| (key.to_owned(), value));
    let env = crate::engine::inputs::Variables::default();
    Runtime::new()
        .unwrap()
        .run(async |runtime| super::import(runtime, &root, &env, &set).await)
        .unwrap();
    // The lint tables of a file: its text from its first lint table to its next table of another kind.
    let lints = |path: &str| {
        let text = fs::read_to_string(root.join(path)).unwrap();
        let tables = text.split("\n\n").filter(|table| table.contains("lints"));
        tables.collect::<Vec<_>>().join("\n\n").trim_end().to_owned()
    };
    let native = [
        "subrosa.toml",
        "inherits/subrosa.toml",
        "own/subrosa.toml",
        "none/subrosa.toml",
    ]
    .map(lints);
    assert_eq!(
        native,
        [
            "[lints]\nunsafe_code = \"deny\"\nmissing_docs = \"warn\"",
            "[lints]\nworkspace = false\nunsafe_code = \"deny\"",
            "[lints]\nworkspace = false\nunused_qualifications = \"warn\"",
            "[lints]\nworkspace = false",
        ]
    );
    let exported = ["Cargo.toml", "inherits/Cargo.toml", "own/Cargo.toml", "none/Cargo.toml"].map(lints);
    assert_eq!(
        exported,
        [
            "[lints]\nworkspace = true\n\n[workspace.lints.rust]\nunsafe_code = \"deny\"\nmissing_docs = \"warn\"",
            "[lints.rust]\nunsafe_code = \"deny\"",
            "[lints.rust]\nunused_qualifications = \"warn\"",
            "",
        ]
    );
}

/// Contract: `sr import` maps the package that `cargo fuzz init` writes. Each `[[bin]]` becomes a
/// `fuzz` crate, and its `test`, `doc`, and `bench` keys go with no line. A SR3004 line names each `fuzz` crate and its
/// corpus.
///
/// A package at `fuzz/` that is the root of its own workspace becomes a member of the domain `fuzz`. It is such a root
/// beside a lone root package, when it declares `[workspace]`, and when the root workspace excludes it. Its `Cargo.lock`
/// becomes `subrosa.fuzz.lock`, and the git records of that lock give the full revision of a short `rev`. The channel of
/// its own toolchain file becomes the compiler of the domain. It inherits
/// from its own `[workspace]`, and each other root table of it gives a line. It takes the lints that Cargo gives it:
/// those of its own `[workspace]`, and no lint of the root. So it holds `[lints] workspace = false` beside a root with
/// lints. The patch entries of each workspace stay in its own domain. A member that
/// inherits the workspace lints takes no copy of them, because the root package holds them.
///
/// The `[profile.release]` of the workspace of the package gives `[profile.fuzz]` each setting that `cargo fuzz build`
/// keeps. cargo-fuzz sets `debug`, `debug-assertions`, and `codegen-units`, so `overflow-checks` stays only beside
/// `debug-assertions = true`. A package that the root workspace lists stays in the default domain. A package of
/// cargo-fuzz that the import does not take gives a line.
///
/// Catches a `[[bin]]` imported as a binary, a reported key of a `[[bin]]`, and a package of its own workspace that the
/// import leaves out or puts in the default domain. Also catches a lost lock of the domain, a short `rev` that a resolve
/// fetches, and a kept `!fuzz` entry. Also catches an inheritance from the root workspace, a root table that goes with
/// no line, a root lint that reaches the package, a root `[patch]` that reaches it, a copy of the lints of
/// the root in a member, and a setting that cargo-fuzz sets in `[profile.fuzz]`.
///
/// Oracle: the files that `cargo fuzz init`, `cargo fuzz init --fuzzing-workspace=true`, and `cargo fuzz add second` of
/// cargo-fuzz 0.13.2 write in the package of `cargo new --lib parser` (2026-11-12). Also the flags of
/// `FuzzProject::cargo` of cargo-fuzz 0.13.2, and the native text of each case, by hand.
#[test]
fn cargo_fuzz_init_imports_as_fuzz_crates() {
    let fuzz = "[package]\nname = \"parser-fuzz\"\nversion = \"0.0.0\"\npublish = false\nedition = \"2024\"\n\n\
                [package.metadata]\ncargo-fuzz = true\n\n[dependencies]\nlibfuzzer-sys = \"0.4\"\n\n\
                [dependencies.parser]\npath = \"..\"\n<workspace>\n\
                [[bin]]\nname = \"fuzz_target_1\"\npath = \"fuzz_targets/fuzz_target_1.rs\"\ntest = false\ndoc = false\n\
                bench = false\n\n\
                [[bin]]\nname = \"second\"\npath = \"fuzz_targets/second.rs\"\ntest = false\ndoc = false\n\
                bench = false\n";
    let workspace = "\n# Use independent workspace for fuzzers\n[workspace]\nmembers = [\".\"]\n";
    let target = "#![no_main]\n\nuse libfuzzer_sys::fuzz_target;\n\nfuzz_target!(|data: &[u8]| {\n    \
                  // fuzzed code goes here\n});\n";
    let parser = "[package]\nname = \"parser\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n";
    let checksum = "0".repeat(64);
    let lock = format!(
        "version = 4\n\n[[package]]\nname = \"libfuzzer-sys\"\nversion = \"0.4.13\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"{checksum}\"\n\n\
         [[package]]\nname = \"parser\"\nversion = \"0.1.0\"\n\n\
         [[package]]\nname = \"parser-fuzz\"\nversion = \"0.0.0\"\ndependencies = [\n \"libfuzzer-sys\",\n \"parser\",\n]\n"
    );
    // cargo-fuzz sets the first three settings, and `overflow-checks` follows `debug-assertions`.
    let release = "\n[profile.release]\ndebug = 1\ndebug-assertions = false\ncodegen-units = 16\noverflow-checks = false\n\
                   lto = \"thin\"\npanic = \"abort\"\n";
    let lexer = "[package]\nname = \"lexer\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[lints]\nworkspace = true\n";
    let import = |name: &str, [root, fuzz, lock]: [&str; 3]| {
        let dir = std::env::temp_dir().join(format!("sr-import-{name}-{}", std::process::id()));
        fs::remove_dir_all(&dir).unwrap_or_default();
        let files = [
            ("Cargo.toml", root),
            ("Cargo.lock", ""),
            ("src/lib.rs", ""),
            ("fuzz/Cargo.toml", fuzz),
            ("fuzz/Cargo.lock", lock),
            ("fuzz/.gitignore", "target\ncorpus\nartifacts\ncoverage\n"),
            (
                "fuzz/rust-toolchain.toml",
                "[toolchain]\nchannel = \"nightly-2026-12-05\"\ncomponents = [\"rust-src\"]\n",
            ),
            ("fuzz/fuzz_targets/fuzz_target_1.rs", target),
            ("fuzz/fuzz_targets/second.rs", target),
            // A member that inherits the workspace lints, when the root workspace names it.
            ("lexer/Cargo.toml", lexer),
            ("lexer/src/lib.rs", ""),
        ];
        write_files(&dir, &files);
        let set = [("index", ""), ("dist", "")].map(|(key, value)| (key.to_owned(), value.to_owned()));
        let (imported, files) = proposals(&dir, &Default::default(), &set).unwrap();
        let lines: Vec<String> = (report(&imported, &dir).into_iter())
            .filter(|line| line.code != "SR6006")
            .map(|line| format!("{} {} {}", line.code, line.message, line.notes.join(" ")))
            .collect();
        let read = |path: &str| files.get(path).cloned().unwrap_or_default();
        let written = [
            read("subrosa.toml"),
            read("fuzz/subrosa.toml"),
            read("subrosa.fuzz.lock"),
            read("lexer/subrosa.toml"),
        ];
        fs::remove_dir_all(&dir).unwrap_or_default();
        (lines, written, imported.cargo)
    };
    let replayed = "SR3004 fuzz/Cargo.toml: each `[[bin]]` is not imported as written it is a `fuzz` crate, and \
                `sr test kind:fuzz` replays its corpus `corpus/<name>/`. `cargo fuzz init` makes git ignore `corpus/`, so \
                the corpus can be on this machine only"
        .to_owned();
    // Import scopes the patches and release profile of the independent workspace.
    let apart = |what: &str| {
        format!(
            "SR3002 fuzz/Cargo.toml: {what} is not imported as written the import takes the `[workspace]` of the package \
             of cargo-fuzz as the domain `fuzz`, and its `[profile.release]` as `[profile.fuzz]`, and scopes its patches to that domain"
        )
    };
    // The domain takes the channel of the toolchain file of the package.
    let components =
        "SR3002 fuzz/rust-toolchain.toml: `toolchain.components` is not imported as written a lock domain \
                      names only the release of its compiler"
            .to_owned();
    let member = "[package]\nname = \"parser-fuzz\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = []\n\n\
                  [package.metadata]\ncargo-fuzz = true\n\n[deps]\nlibfuzzer-sys = \"0.4\"\nparser = { member = \"parser\", version = \"*\" }\n\n\
                  [crates.fuzz_target_1]\nkind = \"fuzz\"\npath = \"fuzz_targets/fuzz_target_1.rs\"\n\n\
                  [crates.second]\nkind = \"fuzz\"\npath = \"fuzz_targets/second.rs\"\n";
    let local = member.replace("member = \"parser\", version = \"*\"", "path = \"..\"");
    let domain = "[workspace]\nmembers = [\"fuzz\"]\ndefault-members = [\"parser\"]\n\n[domains.fuzz]\nroot = \"fuzz\"\nmembers = [\"fuzz\"]\ntoolchain = \"nightly-2026-12-05\"\n";
    let package = "\n[package]\nname = \"parser\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = true\n";
    let record = format!("[package.\"libfuzzer-sys 0.4\"]\nversion = \"0.4.13\"\nsha256 = \"{checksum}\"\n");

    // `cargo fuzz init` beside a lone root package: the package is the root of its own workspace. The lint of the root
    // does not reach the fuzz crates. Its `[profile.release]` turns `debug-assertions` on, so `overflow-checks` stays. Each
    // setting of a table of `release` stays, and a setting with no native value and each other profile give a line.
    let lints = "\n[lints.rust]\nmissing_docs = \"deny\"\n";
    let own_release = "\n[profile.release]\ndebug = 1\ndebug-assertions = true\ncodegen-units = 16\n\
                       overflow-checks = false\nlto = \"thin\"\npanic = \"abort\"\nrpath = true\n\n\
                       [profile.release.build-override]\nopt-level = 2\n\n[profile.release.package.parser]\ndebug = true\n\n\
                       [profile.dev]\nopt-level = 1\n";
    let (found, [root, written, locked, _], cargo) = import(
        "fuzz-apart",
        [
            &format!("{parser}{lints}"),
            &(fuzz.replace("<workspace>", "") + own_release),
            &lock,
        ],
    );
    let rpath = "SR3002 fuzz/Cargo.toml: `profile.release.rpath` is not imported as written native profiles have no \
                 `rpath`";
    let fuzz_profile = "\n[profile.fuzz]\noverflow-checks = false\nlto = \"thin\"\npanic = \"abort\"\n\n\
                        [profile.fuzz.host]\nopt-level = 2\n\n[profile.fuzz.packages.parser]\ndebug = \"full\"\n";
    let lines = [
        apart("`profile.dev`"),
        rpath.to_owned(),
        components.clone(),
        replayed.clone(),
    ];
    assert_eq!(
        (found, root, written),
        (
            lines.to_vec(),
            format!("{domain}{DEPS}{fuzz_profile}{POLICY}{package}\n[lints]\nmissing_docs = \"deny\"\n"),
            format!("{local}\n[lints]\nworkspace = false\n")
        )
    );
    assert!(locked.contains(&record), "{locked}");
    assert_eq!(
        cargo,
        ["Cargo.toml", "fuzz/Cargo.toml", "Cargo.lock", "fuzz/Cargo.lock"]
    );

    // `--fuzzing-workspace=true` beside a root workspace that does not name it. The package inherits from its own
    // `[workspace]`, its `[patch]` gives a line, and its lock gives the full revision of a short `rev`. The package keeps
    // the lints of its own `[workspace]` alone.
    let full = "abc1234000000000000000000000000000000000";
    let shared = "\n[workspace.package]\nversion = \"0.1.0\"\n\n[workspace.dependencies]\nlibfuzzer-sys = \"0.4\"\n\n\
                  [patch.crates-io]\nlibfuzzer-sys = { git = \"https://example.invalid/libfuzzer\" }\n\n\
                  [workspace.lints.rust]\nunsafe_code = \"forbid\"\n\n[lints]\nworkspace = true\n";
    let inheriting = (fuzz.replace("version = \"0.0.0\"", "version.workspace = true"))
        .replace(
            "libfuzzer-sys = \"0.4\"",
            "libfuzzer-sys = { workspace = true }\n\
             arbitrary = { git = \"https://example.invalid/arbitrary\", rev = \"abc1234\" }",
        )
        .replace("<workspace>", &format!("{workspace}{shared}"));
    let git = format!(
        "[[package]]\nname = \"arbitrary\"\nversion = \"1.4.1\"\n\
         source = \"git+https://example.invalid/arbitrary?rev=abc1234#{full}\"\n\n[[package]]\nname = \"libfuzzer-sys\""
    );
    let git_lock = (lock.replacen("[[package]]\nname = \"libfuzzer-sys\"", &git, 1)).replace(
        "version = \"0.0.0\"\ndependencies = [\n",
        "version = \"0.1.0\"\ndependencies = [\n \"arbitrary\",\n",
    );
    let (found, [root, written, locked, lexer], _) = import(
        "fuzz-own",
        [
            &format!(
                "{parser}\n[lints]\nworkspace = true\n\n[workspace]\nmembers = [\"lexer\"]\n\n\
                 [workspace.lints.rust]\nmissing_docs = \"deny\"\n"
            ),
            &inheriting,
            &git_lock,
        ],
    );
    let rev = format!(
        "SR3004 fuzz/Cargo.toml: `rev = \"abc1234\"` of git dependency `arbitrary` is not imported as written a native \
         `rev` names a full revision, so the import writes `{full}`"
    );
    // The comment of `[workspace]` stays in the member, whose `[workspace]` is a domain of the root now. It
    // comes before the lints that the member inherits from that `[workspace]`.
    let lints = "\n# Cargo.toml: workspace\n# Use independent workspace for fuzzers\n\n[lints]\nworkspace = false\nunsafe_code = \"forbid\"\n";
    let inherited = local.replace("version = \"0.0.0\"", "version = \"0.1.0\"").replace(
        "libfuzzer-sys = \"0.4\"",
        &format!(
            "libfuzzer-sys = {{ version = \"0.4\", registry = \"crates-io\" }}\n\
                 arbitrary = {{ git = \"https://example.invalid/arbitrary\", rev = \"{full}\" }}"
        ),
    ) + lints;
    let lines = [
        components.clone(),
        rev,
        replayed.clone(),
        "SR3004 fuzz/Cargo.toml: git patch `libfuzzer-sys` is not imported as written native needs one reference, so the import pins `branch = \"HEAD\"`"
            .to_owned(),
    ];
    // The root package holds the workspace lints in the root `[lints]`, which cover each crate, so `lexer` takes no copy.
    // The declared member precedes the separate fuzz workspace.
    let members = domain.replacen("[\"fuzz\"]", "[\"lexer\", \"fuzz\"]", 1);
    let lexer_text = "[package]\nname = \"lexer\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = true\n";
    assert_eq!(
        (found, root, written, lexer),
        (
            lines.to_vec(),
            format!(
                "{members}\n[lints]\nmissing_docs = \"deny\"\n{DEPS}\n[patch]\nfuzz-libfuzzer-sys = {{ git = \"https://example.invalid/libfuzzer\", branch = \"HEAD\", package = \"libfuzzer-sys\", from = \"crates-io\", domain = \"fuzz\" }}\n{POLICY}{package}"
            ),
            inherited,
            lexer_text.to_owned()
        )
    );
    assert!(locked.contains(&record), "{locked}");

    // The excluded workspace does not inherit an unused patch from the parent workspace.
    let excluded =
        format!("{parser}\n[workspace]\nexclude = [\"fuzz\"]\n\n[patch.crates-io]\nlog = {{ path = \"log\" }}\n");
    let (found, [root, written, locked, _], _) =
        import("fuzz-excluded", [&excluded, &fuzz.replace("<workspace>", ""), &lock]);
    assert_eq!(
        found,
        [
            components,
            replayed.clone(),
            "SR6013 the `[patch]` entry `log` matches nothing in the resolved graph subrosa.toml, domain `default`, package `log`, replacement { domain = \"default\", from = \"crates-io\", path = \"log\" } no selected dependency requires this replacement in this domain"
                .to_owned(),
        ]
    );
    assert_eq!(
        root,
        format!(
            "{domain}{DEPS}\n[patch]\nlog = {{ path = \"log\", from = \"crates-io\", domain = \"default\" }}\n{POLICY}{package}"
        )
    );
    assert_eq!(written, local);
    assert!(locked.contains(&record), "{locked}");

    // `cargo fuzz init` in a root workspace that lists it: the package is in the default domain.
    let listed = format!("{parser}\n[workspace]\nmembers = [\"fuzz\"]\n{release}");
    let (found, [root, written, locked, _], _) =
        import("fuzz-member", [&listed, &fuzz.replace("<workspace>", ""), &lock]);
    let toolchain = "SR3002 `fuzz/rust-toolchain.toml` is not imported rustup takes it only when Cargo runs inside `fuzz`. \
                     A lock domain can name the compiler of its members: `[domains.<name>] toolchain`";
    let lines = vec![toolchain.to_owned(), replayed];
    assert_eq!((found, written, locked), (lines, member.to_owned(), String::new()));
    assert!(!root.contains("[domains"), "{root}");
    assert!(
        root.contains("\n[profile.fuzz]\nlto = \"thin\"\npanic = \"abort\"\n"),
        "{root}"
    );

    // `cargo fuzz init` beside a root workspace that neither names it nor excludes it: Cargo takes it into no workspace,
    // and neither does the import.
    let (found, [_, written, ..], _) = import(
        "fuzz-unlisted",
        [
            &format!("{parser}\n[workspace]\n"),
            &fuzz.replace("<workspace>", ""),
            &lock,
        ],
    );
    let untaken = "SR3002 fuzz/Cargo.toml: the package `parser-fuzz` of cargo-fuzz is not imported as written the \
                   import takes a package of cargo-fuzz as a member, or at `fuzz/` of the root as the domain `fuzz`";
    assert_eq!((found, written), (vec![untaken.to_owned()], String::new()));
}
