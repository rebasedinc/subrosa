use std::{fs, path::PathBuf};

use super::Dependency;
use crate::{
    engine::Engine,
    project::{Source, Target},
    sys::rt::Runtime,
};

/// Writes `files` under a new scratch directory and lowers the dependency package in its `dep` directory. Returns
/// each crate, dependency, feature, declared cfg, and readme as text, or the messages of the failure. A dependency
/// from a path names its path from the root.
fn lower(files: &[(&str, &str)]) -> Result<[Vec<String>; 5], Vec<String>> {
    let root = crate::scratch::Scratch::new("cargo-lower").unwrap();
    for (path, text) in files {
        let path = root.join("dep").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    Runtime::new().unwrap().run(async |runtime| {
        let mut engine = Engine::new(runtime, Default::default());
        let package = engine
            .get::<Dependency>(runtime, &(root.as_path().into(), PathBuf::from("dep")))
            .await;
        let names = engine.names().read();
        let package = package.map_err(|errors| errors.iter().map(|error| error.message.clone()).collect::<Vec<_>>())?;
        let mut crates: Vec<String> = (package.crates.iter())
            .map(|krate| {
                format!(
                    "{:?} {} {} {:?}",
                    krate.kind,
                    names.text(krate.name),
                    names.text(krate.path),
                    krate.edition
                )
            })
            .collect();
        crates.sort();
        let deps = (package.deps.iter())
            .map(|dep| {
                let Target::External(requirement) = &dep.target else {
                    return format!("{} is not external", names.text(dep.name));
                };
                let spec = dep.spec();
                let features: Vec<&str> = spec.features.iter().map(|&feature| names.text(feature)).collect();
                let when = spec.when.as_ref().map(ToString::to_string);
                let version = requirement.version.as_ref().map(ToString::to_string);
                let defaults = if spec.default_features { "" } else { " no-defaults" };
                let path = match &requirement.source {
                    Source::Path(path) => format!(" path={path}"),
                    _ => String::new(),
                };
                format!(
                    "{:?} {} {version:?} optional={} features={features:?} when={when:?}{defaults}{path}",
                    dep.class,
                    names.text(dep.name),
                    spec.optional
                )
            })
            .collect();
        let features = (package.features.iter())
            .map(|feature| {
                let enables: Vec<&str> = feature.enables.iter().map(|&item| names.text(item)).collect();
                format!("{} = {enables:?}", names.text(feature.name))
            })
            .collect();
        let cfgs = (package.cfgs.iter())
            .map(|cfg| {
                let values: Vec<&str> = cfg.values.iter().map(|&value| names.text(value)).collect();
                format!("{} = {values:?}", names.text(cfg.name))
            })
            .collect();
        Ok([crates, deps, features, cfgs, package.readme.iter().cloned().collect()])
    })
}

/// Cargo target discovery and dependency tables preserve the declared crate kinds, feature activations, and platform conditions.
/// The fixtures supply the expected target and dependency records. Missing activation or target predicates
/// change those records.
#[test]
fn cargo_discovers_the_declared_targets_and_dependencies() {
    let manifest = "[package]\nname = \"dep\"\nversion = \"1.2.3\"\nlinks = \"z\"\nbuild = true\nautotests = true\n\
                    readme = true\n\n\
                    [lib]\ncrate-type = [\"lib\", \"cdylib\", \"rlib\", \"staticlib\"]\n\n\
                    [[bin]]\nname = \"tool\"\npath = \"src/tool.rs\"\n\n[[bin]]\nname = \"dep\"\n\n\
                    [[bin]]\nname = \"extra\"\n\n[[test]]\nname = \"it\"\n\n[[test]]\nname = \"flow\"\n\n\
                    [[bench]]\nname = \"speed\"\n\n\
                    [dependencies]\nserde = { version = \"1\", optional = true }\n\
                    log = { version = \"0.4\", optional = true }\n\n\
                    [target.'cfg(unix)'.dependencies]\nlibc = \"0.2\"\n\n[dev_dependencies]\nquickcheck = \"1\"\n\n\
                    [build-dependencies]\ngen = { version = \"1\", artifact = \"bin\", target = \"target\" }\n\n\
                    [features]\nstd = [\"serde?/std\", \"libc/std\"]\njson = [\"serde/derive\"]\n\
                    trace = [\"dep:log\"]\nkv = [\"log/kv\"]\nlog = [\"dep:log\", \"log/std\"]\n\n\
                    [badges]\nmaintenance = \"none\"\n\n\
                    [lints.rust]\nunexpected_cfgs = { level = \"warn\", check-cfg = ['cfg(simd)', \
                    'cfg(mode, values(\"a\", \"b\"))', 'cfg(unix)', 'cfg(wide, values(any()))', 'cfg(a-b)', \
                    'cfg(x, y, values(\"1\"))', 'cfg(bare, values(none()))', 'cfg(never, values())'] }\n";
    let lowered = lower(&[
        ("Cargo.toml", manifest),
        ("src/lib.rs", ""),
        ("src/main.rs", ""),
        ("src/tool.rs", ""),
        ("src/bin/other.rs", ""),
        ("tests/flow/main.rs", ""),
        ("build.rs", ""),
    ])
    .unwrap();
    assert_eq!(
        lowered,
        [
            vec![
                "Bench speed benches/speed.rs E2015".to_owned(),
                "Bin dep src/main.rs E2015".to_owned(),
                "Bin extra src/bin/extra.rs E2015".to_owned(),
                "Bin tool src/tool.rs E2015".to_owned(),
                "Build build-script-build build.rs E2015".to_owned(),
                "Cdylib dep src/lib.rs E2015".to_owned(),
                "Lib dep src/lib.rs E2015".to_owned(),
                "Staticlib dep src/lib.rs E2015".to_owned(),
                "Test flow tests/flow/main.rs E2015".to_owned(),
                "Test it tests/it.rs E2015".to_owned(),
            ],
            vec![
                "Normal serde Some(\"^1\") optional=true features=[] when=None".to_owned(),
                "Normal log Some(\"^0.4\") optional=true features=[] when=None".to_owned(),
                "Normal libc Some(\"^0.2\") optional=false features=[] when=Some(\"cfg(unix)\")".to_owned(),
                "Test quickcheck Some(\"^1\") optional=false features=[] when=None".to_owned(),
                "Build gen Some(\"^1\") optional=false features=[] when=None".to_owned(),
            ],
            vec![
                "std = [\"serde/std\", \"libc/std\"]".to_owned(),
                "json = [\"dep:serde\", \"serde/derive\", \"serde?\"]".to_owned(),
                "trace = [\"dep:log\"]".to_owned(),
                "kv = [\"dep:log\", \"log/kv\", \"log?\"]".to_owned(),
                "log = [\"dep:log\", \"log/std\"]".to_owned(),
                "serde = [\"dep:serde\"]".to_owned(),
            ],
            vec![
                "simd = []".to_owned(),
                "mode = [\"a\", \"b\"]".to_owned(),
                "x = [\"1\"]".to_owned(),
                "y = [\"1\"]".to_owned(),
                "bare = []".to_owned(),
            ],
            vec!["README.md".to_owned()],
        ]
    );
}

/// Cargo library and explicit target declarations select the correct crate types and source files.
/// The fixture supplies the path and proc-macro type. Applying discovery defaults instead changes the lowered
/// crate.
#[test]
fn cargo_resolves_explicit_crate_types_and_files() {
    let proc_macro = lower(&[
        (
            "Cargo.toml",
            "[package]\nname = \"mac\"\nedition = \"2021\"\n\n[lib]\nproc-macro = true\n",
        ),
        ("src/lib.rs", ""),
    ]);
    let crates = vec!["ProcMacro mac src/lib.rs E2021".to_owned()];
    assert_eq!(
        proc_macro,
        Ok([crates.clone(), Vec::new(), Vec::new(), Vec::new(), Vec::new()])
    );
    let crate_type = lower(&[
        (
            "Cargo.toml",
            "[package]\nname = \"mac\"\nedition = \"2021\"\n\n[lib]\ncrate-type = [\"proc-macro\"]\n",
        ),
        ("src/lib.rs", ""),
    ]);
    assert_eq!(crate_type, Ok([crates, Vec::new(), Vec::new(), Vec::new(), Vec::new()]));
    let renamed = lower(&[
        (
            "Cargo.toml",
            "[package]\nname = \"dep\"\nedition = \"2021\"\nbuild = \"builder/main.rs\"\n\n\
             [lib]\nname = \"dep_core\"\npath = \"src/core.rs\"\n",
        ),
        ("src/lib.rs", ""),
        ("src/core.rs", ""),
        ("builder/main.rs", ""),
    ]);
    let crates = vec![
        "Build build-script-main builder/main.rs E2021".to_owned(),
        "Lib dep_core src/core.rs E2021".to_owned(),
    ];
    assert_eq!(renamed, Ok([crates, Vec::new(), Vec::new(), Vec::new(), Vec::new()]));
    let shared_file = lower(&[
        (
            "Cargo.toml",
            "[package]\nname = \"v8\"\nedition = \"2024\"\n\n[[test]]\nname = \"build\"\npath = \"build.rs\"\n",
        ),
        ("src/lib.rs", ""),
        ("build.rs", ""),
    ]);
    let crates = vec![
        "Build build-script-build build.rs E2024".to_owned(),
        "Lib v8 src/lib.rs E2024".to_owned(),
        "Test build build.rs E2024".to_owned(),
    ];
    assert_eq!(
        shared_file,
        Ok([crates, Vec::new(), Vec::new(), Vec::new(), Vec::new()])
    );
}

/// Inherited fields and dependencies use the nearest workspace that includes the package.
/// The fixtures place settings in an enclosing workspace and exclude one package. Inheriting across that
/// exclusion would accept an invalid manifest.
#[test]
fn cargo_resolves_workspace_inheritance() {
    let inherited = lower(&[("Cargo.toml", "[package]\nname = \"dep\"\nversion.workspace = true\n")]);
    assert_eq!(
        inherited,
        Err(vec![
            "`dep/Cargo.toml` inherits `version`, but it has no workspace".to_owned()
        ])
    );
    let workspace = "[workspace]\nmembers = []\n\n[workspace.package]\nedition = \"2021\"\n\n\
                     [workspace.dependencies]\nlog = \"0.4\"\nnear = { path = \"near\" }\n";
    // A field alone, and dependencies alone, each inherit from the workspace above. A shared path starts there.
    let field = "[package]\nname = \"dep\"\nedition.workspace = true\n";
    let dependency = "[package]\nname = \"dep\"\n\n[dependencies]\nlog.workspace = true\nnear.workspace = true\n";
    let above = |manifest: &str| {
        lower(&[
            ("../Cargo.toml", workspace),
            ("Cargo.toml", manifest),
            ("src/lib.rs", ""),
        ])
    };
    let lib = |edition: &str| vec![format!("Lib dep src/lib.rs {edition}")];
    let shared = vec![
        "Normal log Some(\"^0.4\") optional=false features=[] when=None".to_owned(),
        "Normal near None optional=false features=[] when=None path=near".to_owned(),
    ];
    assert_eq!(
        above(field),
        Ok([lib("E2021"), Vec::new(), Vec::new(), Vec::new(), Vec::new()])
    );
    assert_eq!(
        above(dependency),
        Ok([lib("E2015"), shared, Vec::new(), Vec::new(), Vec::new()])
    );
    // `readme` alone inherits too, and its path starts at the workspace (Cargo 3960fa69b `resolve_relative_path`).
    let readme = workspace.replace("edition = \"2021\"\n", "edition = \"2021\"\nreadme = \"intro.md\"\n");
    assert_eq!(
        lower(&[
            ("../Cargo.toml", &readme),
            ("Cargo.toml", "[package]\nname = \"dep\"\nreadme.workspace = true\n"),
            ("src/lib.rs", "")
        ]),
        Ok([
            lib("E2015"),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec!["../intro.md".to_owned()]
        ])
    );
    // A package with its own `[workspace]` inherits from it, and a shared path starts in its directory.
    let own = "[package]\nname = \"dep\"\nreadme.workspace = true\n\n[workspace]\n\n\
               [workspace.package]\nreadme = \"intro.md\"\n\n[workspace.dependencies]\nnear = { path = \"near\" }\n\n\
               [dependencies]\nnear.workspace = true\n";
    let near = "Normal near None optional=false features=[] when=None path=dep/near".to_owned();
    assert_eq!(
        lower(&[("Cargo.toml", own)]),
        Ok([
            Vec::new(),
            vec![near],
            Vec::new(),
            Vec::new(),
            vec!["intro.md".to_owned()]
        ])
    );
    // Before edition 2024, Cargo ignores `default-features = false` on a use of an entry that enables them (Cargo 1.99:
    // `uses_default_features`). From 2024 it takes it.
    let off = |edition: &str| {
        format!(
            "[package]\nname = \"dep\"\nedition = \"{edition}\"\n\n[dependencies]\nlog = {{ workspace = true, default-features = false }}\n"
        )
    };
    let kept = "Normal log Some(\"^0.4\") optional=false features=[] when=None";
    assert_eq!(above(&off("2021")).unwrap()[1], [kept.to_owned()]);
    assert_eq!(above(&off("2024")).unwrap()[1], [format!("{kept} no-defaults")]);
    // A package that inherits nothing reads no `Cargo.toml` above it, so one that does not parse is no error.
    assert_eq!(
        lower(&[
            ("../Cargo.toml", "["),
            ("Cargo.toml", "[package]\nname = \"dep\"\n"),
            ("src/lib.rs", "")
        ]),
        Ok([lib("E2015"), Vec::new(), Vec::new(), Vec::new(), Vec::new()])
    );
    let excluded = workspace.replace("members = []\n", "members = []\nexclude = [\"dep\"]\n");
    assert_eq!(
        lower(&[("../Cargo.toml", &excluded), ("Cargo.toml", field), ("src/lib.rs", "")]),
        Err(vec![
            "`dep/Cargo.toml` inherits `edition`, but it has no workspace".to_owned()
        ])
    );
}

/// Cargo rejects dependencies with no source and artifact settings outside their declared scope.
/// Each fixture supplies an invalid entry and its expected message. Accepting it would lower a dependency Cargo
/// cannot build.
#[test]
fn cargo_rejects_invalid_dependency_sources_and_artifacts() {
    // Cargo refuses a dependency with no source, `target = "target"` outside a build dependency, and `lib` without
    // `artifact`.
    for (entry, error) in [
        ("foo = {}", "dependency `foo` has no version and no source"),
        (
            "gen = { version = \"1\", artifact = \"bin\", target = \"target\" }",
            "`target = \"target\"` of `gen` is only for a build dependency",
        ),
        (
            "gen = { version = \"1\", lib = true }",
            "`lib` and `target` of `gen` need `artifact`",
        ),
    ] {
        let manifest = format!("[package]\nname = \"dep\"\n\n[dependencies]\n{entry}\n");
        let lowered = lower(&[("Cargo.toml", &manifest)]);
        assert_eq!(lowered, Err(vec![format!("`dep/Cargo.toml`: {error}")]), "{entry}");
    }
}
