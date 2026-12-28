use std::fmt::Write as _;

use super::{Inputs, export, profiles};
use crate::{
    format::cfg::Condition,
    model::Names,
    project::{
        Domain, EnvValue, GitRef, Patch, Profile, ProfileSettings, Settings, Source, TargetFlags, TestGroup,
        TestSettings, Toolchain,
    },
    toolchain::Custom,
    view::{cargo::HeldLock, read::read},
};

fn names() -> Names {
    crate::sys::rt::Runtime::new()
        .unwrap()
        .run(async |runtime| Names::new(runtime.graph()))
}

/// The selected files of an export with the given Cargo lock.
fn export_files<const N: usize>(
    view: &super::View,
    names: &Names,
    settings: &Settings,
    held: &str,
    paths: [&str; N],
) -> [String; N] {
    let held = crate::view::cargo::held(held.as_bytes());
    let inputs = Inputs {
        names: &names.read(),
        settings,
        test: &TestSettings::default(),
        profiles: &[],
        domains: &[],
        solutions: false,
        release: None,
        held: &held,
        unpublished: &[],
    };
    let mut files = export(view, &inputs, &[]).unwrap().files;
    paths.map(|name| {
        let at = files.iter().position(|(path, _)| path == name).unwrap();
        files.swap_remove(at).1
    })
}

/// The view of a root package `root` and a member `app`, with `deps` as the dependencies of `app`, `bound` as the
/// records that the lock binds to it, and `crates` as the crates of `app`.
fn view(deps: &str, bound: &str, crates: &str) -> String {
    let record = |id: &str| {
        let name = id.split(' ').next().unwrap();
        format!(
            r#"{{"type":"record","domain":"default","id":"{id}","name":"{name}","version":"1.0.0","source":{{"registry":"crates-io"}},"checksum":"sha256:{}","deps":[]}}"#,
            "a".repeat(64)
        )
    };
    let records: Vec<String> = bound.split(',').filter(|id| !id.is_empty()).map(record).collect();
    [
        r#"{"type":"view","root":"/r","store":"/s","missing":["compiler-facts"]}"#.to_owned(),
        r#"{"type":"workspace","members":["app"],"exclude":["app/tests/fixture"],"unexcluded":["!app/tests/fixture"]}"#
            .to_owned(),
        r#"{"type":"package","name":"root","dir":"","domain":"default","version":"0.1.0","publish":[],"edition":"2021","crates":[{"name":"root","kind":"bin","path":"src/main.rs","edition":"2021","test":true}]}"#
            .to_owned(),
        format!(
            r#"{{"type":"package","name":"app","dir":"app","domain":"default","version":"0.1.0","publish":[],"edition":"2021","crates":[{crates}],"deps":[{deps}],"feature-groups":[{{"name":"mode","features":["a","b"]}}],"feature-policy":"each","test-feature-policy":["a"],"replaced":["app-check"]}}"#
        ),
        format!(r#"{{"type":"member","domain":"default","name":"app","deps":[{}]}}"#, {
            let ids: Vec<String> = bound
                .split(',')
                .filter(|id| !id.is_empty())
                .map(|id| format!("\"{id}\""))
                .collect();
            ids.join(",")
        }),
    ]
    .into_iter()
    .chain(records)
    .collect::<Vec<String>>()
    .join("\n")
        + "\n"
}

/// A dependency of `app` on `name` of crates.io, with the members `extra` of its object.
fn dep(name: &str, extra: &str) -> String {
    format!(
        r#"{{"name":"{name}","class":"normal","target":{{"external":{{"name":"{name}","version":"^1","source":{{"registry":"crates-io"}}}}}}{extra}}}"#
    )
}

/// Contract: each native item that the export leaves out gives SR3012, each
/// that Cargo reads with another meaning gives SR3004, and each package that Cargo needs and the lock lacks gives
/// SR3015, in the order of the table: the root, then each member, then the lock. One item gives one line, also when its
/// crates or its dependencies are apart. Catches a row of the table with no line, so an item that disappears silently,
/// a line out of its order, and a line twice. Oracle: the table of the export, applied by hand to one item of each
/// row: a policy, `[test]` with a group that sets only `threads`, `[toolchain] nightly`, `components` and `std` with no
/// `channel`, the four tables of `.cargo/config.toml`, two domains, a solution beside `default`, a declared `coverage`,
/// a profile that sets frame pointers and flags, a table of a package that sets frame pointers, a profile that sets a
/// dependency setting that differs from its host setting, a `ui` crate with two cases, a feature group, a feature
/// policy, the `deps` of a crate with two entries, an artifact entry, `public`, `cfg`, and an edge of another platform
/// under `[toolchain] targets`. Also a `!` entry below a member that `members` names by its path, a declared profile
/// that inherits `fuzz`, which brings `[profile.fuzz]` with `inherits = "release"` and a line for the flags of
/// libFuzzer of each, and a fuzz crate. Its
/// dependency of its own gives no other line. A `ui` crate that replaces a test gives no line. A built-in default gives no line: `debug` of the host of `quick`, which differs from
/// its dependencies in the built-in `dev`.
#[test]
fn the_export_names_each_native_item_with_no_cargo_form() {
    let deps = [
        dep("p", r#","public":true"#),
        dep("c", r#","cfg":["tokio_unstable"]"#),
        dep("s", r#","crate":"app""#),
        dep("z", r#","artifact":{"kinds":["bin"],"target":null,"lib":false}"#),
        dep("w", r#","when":"cfg(windows)""#),
        dep("t", r#","crate":"app""#),
        dep("f", r#","crate":"parse""#),
    ]
    .join(",");
    let crates = concat!(
        r#"{"name":"app","kind":"lib","path":"src/lib.rs","edition":"2021","test":true,"doctest":true,"set":null},"#,
        r#"{"name":"tests/fail/x.rs","kind":"ui","path":"tests/fail/x.rs","edition":"2021","test":true,"set":"app-ui"},"#,
        r#"{"name":"cli","kind":"bin","path":"src/main.rs","edition":"2021","test":true,"set":null},"#,
        r#"{"name":"tests/fail/y.rs","kind":"ui","path":"tests/fail/y.rs","edition":"2021","test":true,"set":"app-ui"},"#,
        r#"{"name":"tests/check/z.rs","kind":"ui","path":"tests/check/z.rs","edition":"2021","test":true,"set":"app-check"},"#,
        r#"{"name":"parse","kind":"fuzz","path":"fuzz/parse.rs","edition":"2021","test":false,"set":null}"#
    );
    let view = read(&view(&deps, "c 1,p 1,s 1,t 1", crates)).unwrap();
    let custom = |name: &str, inherits: &str, own: ProfileSettings| Profile {
        name: name.to_owned(),
        inherits: Some(inherits.to_owned()),
        own,
        ..Profile::default()
    };
    let flags = ProfileSettings {
        frame_pointers: Some(true),
        rustflags: vec![
            "-Zshare-generics".to_owned(),
            "--codegen".to_owned(),
            "split_debuginfo=packed".to_owned(),
        ],
        ..ProfileSettings::default()
    };
    // The host of `quick` keeps `opt-level = 0`, and Cargo gives it the `opt-level` of its dependencies. A table of a
    // package of `quick` sets frame pointers.
    let quick = Profile {
        deps: ProfileSettings {
            opt_level: Some("2"),
            ..ProfileSettings::default()
        },
        packages: vec![(
            "app".to_owned(),
            ProfileSettings {
                frame_pointers: Some(true),
                ..ProfileSettings::default()
            },
        )],
        ..custom("quick", "dev", ProfileSettings::default())
    };
    let coverage = Profile {
        name: "coverage".to_owned(),
        ..Profile::default()
    };
    // A declared profile that inherits `fuzz` brings the built-in `fuzz` into the export.
    let settings = Settings {
        profiles: vec![
            coverage,
            custom("fast", "profiling", flags),
            quick,
            custom("deep", "fuzz", ProfileSettings::default()),
        ],
        targets: vec![TargetFlags {
            condition: Condition::Target("x86_64-unknown-linux-gnu".to_owned()),
            linker: None,
            rustflags: vec!["-Ctarget-feature=+crt-static".to_owned()],
            runner: Vec::new(),
            toolchain: None,
            profile: None,
        }],
        toolchain: Some(Toolchain {
            channel: None,
            targets: vec!["x86_64-unknown-linux-gnu".to_owned()],
            std: vec!["wasm32-wasip2".to_owned()],
            components: vec!["rust-src".to_owned()],
            nightly: Some("nightly-2026-10-15".to_owned()),
        }),
        registries: vec![("corp".to_owned(), "https://corp.test/index".to_owned())],
        vendor: Some("vendor".to_owned()),
        duplicates: Some("deny"),
        required: vec!["check"],
        unify_exempt: vec!["serde".to_owned()],
        min_publish_age: Some(86_400),
        env: vec![("MODE".to_owned(), EnvValue::Text("fast".to_owned()))],
        ..Settings::default()
    };
    let names = names();
    let profiles: Vec<_> = (profiles(&names, &settings).unwrap().into_iter())
        .filter(|(name, ..)| matches!(name.as_str(), "coverage" | "fuzz" | "fast" | "quick" | "deep"))
        .collect();
    let inputs = Inputs {
        names: &names.read(),
        settings: &settings,
        test: &TestSettings {
            groups: vec![TestGroup {
                name: "serial".to_owned(),
                tests: Vec::new(),
                fixtures: Vec::new(),
                threads: Some(1),
                cores: None,
                timeout: None,
                slow: None,
                retries: None,
                process: None,
            }],
            ..TestSettings::default()
        },
        profiles: &profiles,
        domains: &[Domain::default(), Domain::default()],
        solutions: true,
        release: None,
        held: &HeldLock::default(),
        unpublished: &[],
    };
    let export = export(&view, &inputs, &[]).unwrap();
    let file = |wanted: &str| &export.files.iter().find(|(path, _)| path == wanted).unwrap().1;
    let root = file("Cargo.toml");
    assert!(root.contains("\ndefault-members = [\".\", \"app\"]\n"), "{root}");
    assert!(root.contains("\n[profile.coverage]\ninherits = \"test\"\n"), "{root}");
    assert!(root.contains("\n[profile.fuzz]\ninherits = \"release\"\n"), "{root}");
    assert!(root.contains("\n[profile.deep]\ninherits = \"fuzz\"\n"), "{root}");
    let fast = root
        .split_once("\n[profile.fast]\n")
        .unwrap()
        .1
        .split("\n[")
        .next()
        .unwrap();
    assert!(
        fast.lines().any(|line| line == "split-debuginfo = \"packed\""),
        "{fast}"
    );
    // The fuzz crate and the dependency that only it declares stay out of the files.
    let app = file("app/Cargo.toml");
    assert!(!app.contains("parse") && !app.contains("\nf = "), "{app}");
    // A group that sets only `threads` is no timeout, slow test, or retry.
    let test = (export.lines.iter()).find(|line| line.message.ends_with("`[test]`"));
    assert_eq!(
        test.map(|line| line.notes.as_slice()),
        Some(&["Cargo has no timeout, slow test, retry, or test group.".to_owned()][..])
    );
    let lines: Vec<(&str, String)> = (export.lines.into_iter())
        .map(|line| (line.code, line.message.clone()))
        .collect();
    let left = |file: &str, item: &str| ("SR3012", format!("`{file}`: the export leaves out {item}"));
    let changed = |file: &str, item: &str| ("SR3004", format!("`{file}`: Cargo reads {item} with another meaning"));
    let expected = vec![
        changed("subrosa.toml", "the features of each dependency"),
        left("subrosa.toml", "the coverage instrumentation of `[profile.coverage]`"),
        left("subrosa.toml", "the flags of libFuzzer of `[profile.fuzz]`"),
        left("subrosa.toml", "`frame-pointers` of `[profile.fast]`"),
        left("subrosa.toml", "`rustflags` of `[profile.fast]`"),
        left("subrosa.toml", "`frame-pointers` of `[profile.quick]`"),
        changed("subrosa.toml", "`opt-level` of `[profile.quick.host]`"),
        left("subrosa.toml", "the flags of libFuzzer of `[profile.deep]`"),
        left("subrosa.toml", "`[policy] duplicates`"),
        left("subrosa.toml", "`[policy] required`"),
        left("subrosa.toml", "`[policy] min-publish-age`"),
        changed("subrosa.toml", "`serde` of `[policy] unify-exempt`"),
        left("subrosa.toml", "`[test]`"),
        left("subrosa.toml", "`[toolchain] nightly`"),
        left("subrosa.toml", "`[toolchain] components`"),
        left("subrosa.toml", "`[toolchain] std`"),
        left("subrosa.toml", "`[env]`"),
        left("subrosa.toml", "`[target]`"),
        left("subrosa.toml", "`[registries]`"),
        left("subrosa.toml", "`[vendor]`"),
        left("subrosa.toml", "the `!` entry `!app/tests/fixture`"),
        left("subrosa.toml", "`[domains]`"),
        left("subrosa.lock", "each solution but `default`"),
        left("app/subrosa.toml", "the `ui` crate `app-ui`"),
        left("app/subrosa.toml", "the fuzz crate `parse`"),
        left("app/subrosa.toml", "the feature group `mode`"),
        left("app/subrosa.toml", "`[policy] features`"),
        left("app/subrosa.toml", "`[policy] test-features`"),
        changed("app/subrosa.toml", "the `deps` of the crate `app`"),
        left("app/subrosa.toml", "`public` of the dependency `p`"),
        left("app/subrosa.toml", "`cfg` of the dependency `c`"),
        left("app/subrosa.toml", "the artifact dependency `z`"),
        (
            "SR3015",
            "`Cargo.lock`: Cargo needs `w` for `app`, which `subrosa.lock` lacks".to_owned(),
        ),
    ];
    assert_eq!(lines, expected);
}

/// Contract: the export loses no need of built files without a word. With a locked nightly, each entry holds the keys
/// that Cargo reads with `-Z bindeps`, and `rust-toolchain.toml` names the target of each file but that of a custom
/// toolchain, whose library is in no dist. The entry of a file from a lock domain with a `target` names that target. A
/// stable Cargo refuses the whole workspace for `artifact`. So with a locked stable, an entry keeps its library alone,
/// and an entry with no `lib = true` leaves the manifest, `Cargo.lock`, and each feature that names it. No Cargo takes
/// a file of the own package, a procedural macro, or one package by two names, so the first name that stays holds the
/// package. Cargo accepts an optional second name until a feature activates it, so it stays, before the first name too.
/// One line names each lost need and each optional second name at its entry, with what to do. Catches an export that
/// loses the library or the target of a domain, a key or a value that Cargo refuses, a toolchain file that stops each
/// command of Cargo offline, a feature or a record of `Cargo.lock` that names no entry of a manifest, a name that Cargo
/// refuses later with no word, and a line with no place. Oracle: the keys of RFC 3028, and what stock Cargo and rustup
/// refuse, by hand.
#[test]
fn the_export_writes_or_names_each_need_of_built_files() {
    let files = |kinds: &str, target: &str, lib: bool| {
        format!(r#","artifact":{{"kinds":[{kinds}],"target":{target},"lib":{lib}}}"#)
    };
    let own = |name: &str, class: &str, target: &str, files: &str| {
        format!(r#"{{"name":"{name}","class":"{class}","target":{target}{files}}}"#)
    };
    let bin = files(r#""bin""#, "null", false);
    let deps = [
        dep("gen", &files(r#""cdylib:gen""#, r#""host""#, false)),
        dep("kit", &files(r#""bin","bin:kit""#, r#""wasm32-unknown-unknown""#, true)),
        dep(
            "tool",
            &(files(r#""bin:Un-Pack""#, r#""target""#, false) + r#","optional":true"#),
        )
        .replace("normal", "build"),
        own("guest", "normal", r#"{"member":"guest"}"#, &bin),
        dep("plug", &files(r#""proc-macro""#, "null", false)),
        own("also", "normal", r#"{"member":"root"}"#, r#","optional":true"#),
        own("root", "normal", r#"{"member":"root"}"#, ""),
        own("twin", "normal", r#"{"member":"root"}"#, &bin),
        own("app", "test", r#"{"crate":"app"}"#, &bin),
        own("again", "test", r#"{"member":"root"}"#, ""),
    ]
    .join(",");
    let library = r#"{"name":"app","kind":"lib","path":"src/lib.rs","edition":"2021"}"#;
    let features =
        r#","features":[{"name":"pack","enables":["dep:also","dep:tool","gen/std","kit/std"]}],"feature-groups""#;
    let view = view(&deps, "gen 1,kit 1,plug 1,tool 1", library).replace(r#","feature-groups""#, features)
        + r#"{"type":"package","name":"guest","dir":"guest","domain":"vm","version":"0.1.0","publish":[],"edition":"2021","crates":[{"name":"guest","kind":"bin","path":"src/main.rs","edition":"2021"}]}
{"type":"member","domain":"vm","name":"guest","deps":[]}
"#;
    let view = read(&view).unwrap();
    let vm = Domain {
        name: "vm".to_owned(),
        toolchain: Some("vendor".to_owned()),
        target: Some("riscv32im-risc0-zkvm-elf".to_owned()),
        ..Domain::default()
    };
    let vendor = Custom {
        release: crate::resolve::release("1.97.0").unwrap(),
        archives: Vec::new(),
    };
    let native = "[deps]\ngen = 1\nkit = 2\nplug = 3\ntwin = 4\nalso = 8\nguest = 9\n[build-deps]\ntool = 5\n[test-deps]\napp = 6\nagain = 7\n";
    let manifests = [("app/subrosa.toml".to_owned(), native.to_owned())];
    let names = names();
    let exported = |channel: &str| {
        let settings = Settings {
            toolchain: Some(Toolchain {
                channel: Some(channel.to_owned()),
                components: Vec::new(),
                std: Vec::new(),
                targets: Vec::new(),
                nightly: None,
            }),
            toolchains: vec![("vendor".to_owned(), vendor.clone())],
            ..Settings::default()
        };
        let inputs = Inputs {
            names: &names.read(),
            settings: &settings,
            test: &TestSettings::default(),
            profiles: &[],
            domains: std::slice::from_ref(&vm),
            solutions: false,
            release: crate::resolve::release(channel),
            held: &HeldLock::default(),
            unpublished: &[],
        };
        let export = export(&view, &inputs, &manifests).unwrap();
        let file = |wanted: &str| &export.files.iter().find(|(path, _)| path == wanted).unwrap().1;
        let manifest = file("app/Cargo.toml")
            .split_once("\n[features]\n")
            .unwrap()
            .1
            .to_owned();
        let locked: Vec<String> = (file("Cargo.lock").lines())
            .filter_map(|line| Some(line.strip_prefix("name = \"")?.trim_end_matches('"').to_owned()))
            .collect();
        let lines: Vec<(&str, String, String)> = (export.lines.into_iter())
            .filter_map(|line| {
                let place = native.get(line.located()?.span.clone())?;
                Some((line.code, format!("{place} {}", line.message), line.help.concat()))
            })
            .collect();
        (manifest, locked, file("rust-toolchain.toml").clone(), lines)
    };
    let left = |place: u8, item: &str, help: &str| {
        let message = format!("{place} `app/subrosa.toml`: the export leaves out {item}");
        ("SR3012", message, help.to_owned())
    };
    let split = "move that crate of `app` into a member package of its own";
    let one = |name: &str| format!("give the package of `{name}` one name in `app/subrosa.toml`");
    let also = || {
        let message = "8 `app/subrosa.toml`: Cargo reads the dependency `also` with another meaning";
        ("SR3004", message.to_owned(), one("also"))
    };
    let (manifest, locked, toolchain, lines) = exported("nightly-2026-12-05");
    assert_eq!(
        manifest,
        "pack = [\"dep:also\", \"dep:tool\", \"gen/std\", \"kit/std\"]\n\n\
         [dependencies]\nalso = { version = \"0.1.0\", path = \"..\", package = \"root\", optional = true }\n\
         gen = { version = \"^1\", artifact = [\"cdylib\"] }\n\
         guest = { version = \"0.1.0\", path = \"../guest\", artifact = [\"bin\"], target = \"riscv32im-risc0-zkvm-elf\" }\n\
         kit = { version = \"^1\", artifact = [\"bin\"], target = \"wasm32-unknown-unknown\", lib = true }\n\
         root = { version = \"0.1.0\", path = \"..\" }\n\n\
         [build-dependencies]\ntool = { version = \"^1\", optional = true, artifact = [\"bin:Un-Pack\"], target = \"target\" }\n"
    );
    assert_eq!(locked, ["app", "gen", "guest", "kit", "root", "tool"]);
    assert!(
        toolchain.ends_with("\ntargets = [\"wasm32-unknown-unknown\"]\n"),
        "{toolchain}"
    );
    assert_eq!(
        lines,
        [
            (
                "SR3004",
                "1 `app/subrosa.toml`: Cargo reads `target` of the dependency `gen` with another meaning".to_owned(),
                String::new()
            ),
            left(3, "the artifact dependency `plug`", "build `app` with `sr`"),
            also(),
            left(4, "the dependency `twin`", &one("twin")),
            left(6, "the artifact dependency `app`", split),
            left(7, "the dependency `again`", &one("again")),
        ]
    );
    let (manifest, locked, toolchain, lines) = exported("1.90.0");
    assert_eq!(
        manifest,
        "pack = [\"dep:also\", \"kit/std\"]\n\n\
         [dependencies]\nalso = { version = \"0.1.0\", path = \"..\", package = \"root\", optional = true }\n\
         kit = { version = \"^1\" }\nroot = { version = \"0.1.0\", path = \"..\" }\n"
    );
    assert_eq!(locked, ["app", "guest", "kit", "root"]);
    assert!(toolchain.ends_with("\nchannel = \"1.90.0\"\n"), "{toolchain}");
    let help = "build `app` with `sr`, or give `[toolchain] channel` a nightly and run `sr export`";
    assert_eq!(
        lines,
        [
            left(1, "the artifact dependency `gen`", help),
            left(2, "`artifact` of the dependency `kit`, and keeps its library", help),
            left(5, "the artifact dependency `tool`", help),
            left(9, "the artifact dependency `guest`", help),
            left(3, "the artifact dependency `plug`", help),
            also(),
            left(4, "the artifact dependency `twin`", help),
            left(6, "the artifact dependency `app`", split),
            left(7, "the dependency `again`", &one("again")),
        ]
    );
}

/// Contract: a project with no Cargo form gives SR3014 and no file: a package
/// with two library crates, two domains that bind two versions of one compatibility line, and two entries of one
/// dependency of a package that differ. Catches an export that writes a manifest that Cargo refuses, or a lock that one
/// resolve of Cargo cannot hold. Oracle: the three cases above, by hand.
#[test]
fn a_project_with_no_cargo_form_gives_sr3014_and_no_file() {
    let settings = Settings::default();
    let names = names();
    let inputs = Inputs {
        names: &names.read(),
        settings: &settings,
        test: &TestSettings::default(),
        profiles: &[],
        domains: &[],
        solutions: false,
        release: None,
        held: &HeldLock::default(),
        unpublished: &[],
    };
    let errors = |view: &str| -> Vec<(&str, String)> {
        (export(&read(view).unwrap(), &inputs, &[]).unwrap_err().into_iter())
            .map(|error| (error.code, error.message.clone()))
            .collect()
    };
    let libraries = concat!(
        r#"{"name":"app","kind":"lib","path":"src/lib.rs","edition":"2021"},"#,
        r#"{"name":"app-macros","kind":"proc-macro","path":"macros/lib.rs","edition":"2021"}"#
    );
    assert_eq!(
        errors(&view("", "", libraries)),
        [(
            "SR3014",
            "`app/subrosa.toml`: the package `app` has the library crates `app`, `app-macros`, and a Cargo package holds \
             one library"
                .to_owned()
        )]
    );
    let lib = r#"{"name":"app","kind":"lib","path":"src/lib.rs","edition":"2021"}"#;
    let twice = [
        dep("s", r#","crate":"app","features":["x"]"#),
        dep("s", r#","crate":"other""#),
    ]
    .join(",");
    assert_eq!(
        errors(&view(&twice, "s 1", lib)),
        [(
            "SR3014",
            "`app/subrosa.toml`: two entries of the dependency `s` differ, and a Cargo package holds one entry of each \
             name"
                .to_owned()
        )]
    );
    let domains = view("", "", lib).replace(
        r#""deps":[]}"#,
        r#""deps":[]}
{"type":"record","domain":"default","id":"q 1","name":"q","version":"1.2.0","source":{"registry":"crates-io"},"checksum":null,"deps":[]}
{"type":"record","domain":"tools","id":"q 1","name":"q","version":"1.3.0","source":{"registry":"crates-io"},"checksum":null,"deps":[]}"#,
    );
    assert_eq!(
        errors(&domains),
        [(
            "SR3014",
            "`subrosa.toml`: the domains `default` and `tools` bind `q` 1.2.0 and 1.3.0, two versions of one \
             compatibility line, and one resolve of Cargo holds one"
                .to_owned()
        )]
    );
}

/// Contract: the `Cargo.lock` of the export holds each native record, then what the `Cargo.lock` of the project binds
/// beyond them, because Cargo locks packages that no build reaches (an optional dependency that an enabled feature
/// names as `dep?/feature`). A native record takes the edges of its package in that file only at the same version. An
/// edge to a compatibility line that a native record holds goes to that record. A package that no kept edge reaches
/// leaves. So the export of a project that changed nothing is the file that Cargo wrote, and `cargo --locked` accepts
/// it. Catches an export of the native records alone.
/// A member takes such an edge only to a package that its manifest names, so a dependency that the manifest lost leaves
/// the file. Also catches a kept edge of another version of a package, a second record of one line, a kept package that
/// no edge reaches, and a kept edge of a member to a package that its manifest names no more. Oracle: the format of
/// `Cargo.lock` and the rules above, by hand: `clock 1.0.0` names `macros`, which no native record binds, `macros` names
/// `base` and `parse`, nothing names `ghost`, and the manifest of `app` names `base` and `clock` alone.
#[test]
fn the_export_keeps_what_only_the_lock_rule_of_cargo_needs() {
    let registry = "registry+https://github.com/rust-lang/crates.io-index";
    let package = |name: &str, version: &str, digit: Option<&str>, dependencies: &[&str]| {
        let mut text = format!("\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\n");
        if let Some(digit) = digit {
            writeln!(text, "source = \"{registry}\"\nchecksum = \"{}\"", digit.repeat(64)).unwrap();
        }
        if !dependencies.is_empty() {
            let listed: Vec<String> = dependencies.iter().map(|dep| format!(" \"{dep}\",\n")).collect();
            writeln!(text, "dependencies = [\n{}]", listed.concat()).unwrap();
        }
        text
    };
    let header = "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\n\
                  version = 4\n";
    // The lock that Cargo wrote, with the version of `base` and of `clock`, with `ghost` or not, and with an edge of `app`
    // to `parse` or not.
    let cargo = |base: &str, clock: &str, (ghost, parse): (bool, bool)| {
        let named: &[&str] = if parse {
            &["base", "clock", "parse"]
        } else {
            &["base", "clock"]
        };
        let mut packages = vec![
            package("app", "0.1.0", None, named),
            package("base", base, Some("a"), &[]),
            package("clock", clock, Some("a"), &["macros"]),
        ];
        if ghost {
            packages.push(package("ghost", "3.0.0", Some("c"), &["macros"]));
        }
        packages.push(package("macros", "1.4.0", Some("b"), &["base", "parse"]));
        packages.push(package("parse", "0.2.0", Some("d"), &[]));
        packages.push(package("root", "0.1.0", None, &[]));
        header.to_owned() + &packages.concat()
    };
    let native = header.to_owned()
        + &[
            package("app", "0.1.0", None, &["base", "clock"]),
            package("base", "1.0.0", Some("a"), &[]),
            package("clock", "1.0.0", Some("a"), &[]),
            package("root", "0.1.0", None, &[]),
        ]
        .concat();
    let library = r#"{"name":"app","kind":"lib","path":"src/lib.rs","edition":"2021"}"#;
    // Cargo also locks dependencies for platforms outside the configured target.
    let data = view(
        &[dep("base", ""), dep("clock", "")].join(","),
        "base 1,clock 1",
        library,
    )
    .replace(r#""compiler-facts""#, r#""sources","compiler-facts""#);
    let view = read(&data).unwrap();
    let settings = Settings {
        toolchain: Some(Toolchain {
            channel: None,
            components: Vec::new(),
            std: Vec::new(),
            targets: vec!["x86_64-unknown-linux-gnu".to_owned()],
            nightly: None,
        }),
        ..Settings::default()
    };
    let names = names();
    let exported = |held: &str| {
        let [lock] = export_files(&view, &names, &settings, held, ["Cargo.lock"]);
        lock
    };
    let kept = cargo("1.0.0", "1.0.0", (false, false));
    assert_eq!(exported(""), native);
    assert_eq!(exported(&kept), kept);
    assert_eq!(exported(&cargo("1.0.0", "1.0.0", (true, false))), kept);
    assert_eq!(exported(&cargo("1.0.5", "1.0.0", (false, false))), kept);
    assert_eq!(exported(&cargo("1.0.0", "0.9.0", (false, false))), native);
    assert_eq!(exported(&cargo("1.0.0", "0.9.0", (false, true))), native);
}

/// Contract (promise 11.22): the import changes no byte of `Cargo.lock`, and stock Cargo takes it with `--locked`. With
/// `--locked`, Cargo keeps a file that binds the packages of its resolve, whatever its format, its order, and its line
/// endings. So the export keeps the text of such a file. Catches the export of format 4 over a file of format 1 or 3
/// (cfg-if and tracing, 2026-12-02), and of LF lines over CRLF ones (axum on Windows). A file that binds another
/// checksum, or one more package, takes the export. Oracle: the format of `Cargo.lock` 1, 3, and 4, by hand, for the
/// packages `app`, `base`, `clock`, and `root` of the view.
#[test]
fn the_export_keeps_a_cargo_lock_that_binds_its_packages() {
    let registry = "registry+https://github.com/rust-lang/crates.io-index";
    let a = "a".repeat(64);
    let header = "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\n";
    // The packages in formats 2 to 4, with the checksum `clock` of `clock` and one more package `more`.
    let packages = |clock: &str, more: &str| {
        format!(
            "\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"base\",\n \"clock\",\n]\n\n\
             [[package]]\nname = \"base\"\nversion = \"1.0.0\"\nsource = \"{registry}\"\nchecksum = \"{a}\"\n\n\
             [[package]]\nname = \"clock\"\nversion = \"1.0.0\"\nsource = \"{registry}\"\nchecksum = \"{clock}\"\n{more}\n\
             [[package]]\nname = \"root\"\nversion = \"0.1.0\"\n"
        )
    };
    let native = format!("{header}version = 4\n{}", packages(&a, ""));
    let three = format!("{header}version = 3\n{}", packages(&a, ""));
    let one = format!(
        "{header}[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \
         \"base 1.0.0 ({registry})\",\n \"clock 1.0.0 ({registry})\",\n]\n\n\
         [[package]]\nname = \"base\"\nversion = \"1.0.0\"\nsource = \"{registry}\"\n\n\
         [[package]]\nname = \"clock\"\nversion = \"1.0.0\"\nsource = \"{registry}\"\n\n\
         [[package]]\nname = \"root\"\nversion = \"0.1.0\"\n\n\
         [metadata]\n\"checksum base 1.0.0 ({registry})\" = \"{a}\"\n\"checksum clock 1.0.0 ({registry})\" = \"{a}\"\n"
    );
    let crlf = native.replace('\n', "\r\n");
    let other = format!("{header}version = 4\n{}", packages(&"b".repeat(64), ""));
    let more = format!(
        "{header}version = 4\n{}",
        packages(
            &a,
            &format!("\n[[package]]\nname = \"more\"\nversion = \"1.0.0\"\nsource = \"{registry}\"\n")
        )
    );
    let library = r#"{"name":"app","kind":"lib","path":"src/lib.rs","edition":"2021"}"#;
    let view = read(&view(
        &[dep("base", ""), dep("clock", "")].join(","),
        "base 1,clock 1",
        library,
    ))
    .unwrap();
    let names = names();
    let settings = Settings::default();
    let exported = |held: &str| {
        let [lock] = export_files(&view, &names, &settings, held, ["Cargo.lock"]);
        lock
    };
    assert_eq!(exported(""), native);
    for kept in [&native, &three, &one, &crlf] {
        assert_eq!(exported(kept), *kept);
    }
    for changed in [&other, &more] {
        assert_eq!(exported(changed), native);
    }
}

/// Contract (promise 11.22): the `Cargo.lock` of the export binds each edge of a package outside the workspace to a
/// member, which the resolve of the export names in the edges of the record by the name of the member
/// (`resolve::CargoLock`): an edge of a registry package to the member that a root `[patch]` gives, and an edge of a
/// path package to a member. Catches the locks of serde, rustls, and tokio (2026-12-02), whose registry packages lost
/// each edge to the patched member, and the lock of rscrypto, whose path package `rscrypto-fuzz-support` lost its edge
/// to the root member. Oracle: the format of `Cargo.lock`, by hand: `user` and the path package `helper` name `base`.
#[test]
fn the_export_binds_the_edge_of_a_record_to_a_member() {
    let registry = "registry+https://github.com/rust-lang/crates.io-index";
    let a = "a".repeat(64);
    let lines = [
        r#"{"type":"view","root":"/r","store":"/s"}"#.to_owned(),
        r#"{"type":"workspace","members":["app","base"]}"#.to_owned(),
        r#"{"type":"package","name":"app","dir":"app","domain":"default","version":"0.1.0","publish":[],"edition":"2021","crates":[{"name":"app","kind":"lib","path":"src/lib.rs","edition":"2021"}]}"#
            .to_owned(),
        r#"{"type":"package","name":"base","dir":"base","domain":"default","version":"1.2.0","publish":[],"edition":"2021","crates":[{"name":"base","kind":"lib","path":"src/lib.rs","edition":"2021"}]}"#
            .to_owned(),
        r#"{"type":"member","domain":"default","name":"app","deps":["user 1","helper"]}"#.to_owned(),
        format!(
            r#"{{"type":"record","domain":"default","id":"user 1","name":"user","version":"1.0.0","source":{{"registry":"crates-io"}},"checksum":"sha256:{a}","deps":["base"]}}"#
        ),
        r#"{"type":"record","domain":"default","id":"helper","name":"helper","version":"0.1.0","source":{"path":"helper"},"checksum":null,"deps":["base"]}"#
            .to_owned(),
    ];
    let view = read(&(lines.join("\n") + "\n")).unwrap();
    let (names, settings, held) = (names(), Settings::default(), HeldLock::default());
    let inputs = Inputs {
        names: &names.read(),
        settings: &settings,
        test: &TestSettings::default(),
        profiles: &[],
        domains: &[],
        solutions: false,
        release: None,
        held: &held,
        unpublished: &[],
    };
    let files = export(&view, &inputs, &[]).unwrap().files;
    let lock = files.into_iter().find(|(path, _)| path == "Cargo.lock").unwrap().1;
    let expected = format!(
        "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n\
         [[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"helper\",\n \"user\",\n]\n\n\
         [[package]]\nname = \"base\"\nversion = \"1.2.0\"\n\n\
         [[package]]\nname = \"helper\"\nversion = \"0.1.0\"\ndependencies = [\n \"base\",\n]\n\n\
         [[package]]\nname = \"user\"\nversion = \"1.0.0\"\nsource = \"{registry}\"\nchecksum = \"{a}\"\n\
         dependencies = [\n \"base\",\n]\n"
    );
    assert_eq!(lock, expected);
}

/// Contract (promise 11.22): a git `rev` that `Cargo.lock` writes short stays short in the export. A native `rev` names
/// the full revision, and Cargo refuses with `--locked` a lock whose source names another `rev` than the manifest. So
/// the export takes the short form of the `Cargo.lock` of the project for the same URL and the same full revision, in
/// each manifest, in a root `[patch]`, and in the lock. Catches the full revision that the export wrote for
/// `rev = "cd811f7"` of Zed (2026-12-02), and a `[patch]` that kept it beside a short dependency. A file of another
/// revision gives no short form. Oracle: the format of `Cargo.lock` and of a git dependency of Cargo, by hand.
#[test]
fn the_export_keeps_a_short_git_rev_of_the_cargo_lock() {
    let (url, full) = ("https://github.com/o/pet", format!("abc1234{}", "0".repeat(33)));
    let lines = [
        r#"{"type":"view","root":"/r","store":"/s"}"#.to_owned(),
        format!(
            r#"{{"type":"package","name":"app","dir":"","domain":"default","version":"0.1.0","publish":[],"edition":"2024","deps":[{{"name":"pet","class":"normal","target":{{"external":{{"name":"pet","version":null,"source":{{"git":"{url}","rev":"{full}"}}}}}}}}]}}"#
        ),
        format!(r#"{{"type":"member","domain":"default","name":"app","deps":["pet 0.1 (git {url} rev {full})"]}}"#),
        format!(
            r#"{{"type":"record","domain":"default","id":"pet 0.1 (git {url} rev {full})","name":"pet","version":"0.1.0","source":{{"git":"{url}","rev":"{full}"}},"checksum":null,"revision":"sha1:{full}","deps":[]}}"#
        ),
    ];
    let view = read(&(lines.join("\n") + "\n")).unwrap();
    let names = names();
    // A root `[patch]` of the same source takes the same form as the dependency.
    let settings = Settings {
        patches: vec![Patch {
            alias: None,
            domain: None,
            from: None,
            name: "pet".to_owned(),
            source: Source::Git {
                url: url.to_owned(),
                reference: GitRef::Rev(full.clone()),
            },
            version: None,
        }],
        ..Settings::default()
    };
    let held = |revision: &str| {
        format!(
            "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n\
             [[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"pet\",\n]\n\n\
             [[package]]\nname = \"pet\"\nversion = \"0.1.0\"\nsource = \"git+{url}?rev=abc1234#{revision}\"\n"
        )
    };
    let exported = |held: &str| export_files(&view, &names, &settings, held, ["Cargo.toml", "Cargo.lock"]);
    let kept = held(&full);
    let [manifest, lock] = exported(&kept);
    let short = format!("pet = {{ git = \"{url}\", rev = \"abc1234\" }}");
    assert_eq!(manifest.matches(&short).count(), 2, "{manifest}");
    assert_eq!(lock, kept);
    let other = held(&format!("abc1234{}", "f".repeat(33)));
    let [manifest, lock] = exported(&other);
    assert_eq!(manifest.matches(&format!("rev = \"{full}\"")).count(), 2, "{manifest}");
    assert!(
        lock.contains(&format!("source = \"git+{url}?rev={full}#{full}\"")),
        "{lock}"
    );
}

/// Export leaves an independent workspace to its own Cargo files, even when it has ordinary tests.
/// A shared domain named `fuzz` still belongs to the root. Inferring membership from the name
/// or the crate kinds put 67 extra lines in the root lock of rscrypto.
#[test]
fn the_export_leaves_a_cargo_fuzz_workspace_to_its_own_files() {
    let lines = [
        r#"{"type":"view","root":"/r","store":"/s"}"#,
        r#"{"type":"workspace","members":["fuzz","tools"]}"#,
        r#"{"type":"package","name":"root","dir":"","domain":"default","version":"0.1.0","publish":[],"edition":"2021","crates":[{"name":"root","kind":"lib","path":"src/lib.rs","edition":"2021"}]}"#,
        r#"{"type":"package","name":"fz","dir":"fuzz","domain":"isolated","separate":true,"version":"0.0.0","publish":[],"edition":"2021","metadata":{"cargo-fuzz":true},"crates":[{"name":"smoke","kind":"test","path":"tests/smoke.rs","edition":"2021"},{"name":"parse","kind":"fuzz","path":"fuzz_targets/parse.rs","edition":"2021"}],"deps":[{"name":"libfuzzer-sys","class":"normal","target":{"external":{"name":"libfuzzer-sys","version":"^0.4","source":{"registry":"crates-io"}}}}]}"#,
        r#"{"type":"package","name":"tools","dir":"tools","domain":"fuzz","version":"0.1.0","publish":[],"edition":"2021","crates":[{"name":"tools","kind":"lib","path":"src/lib.rs","edition":"2021"}]}"#,
        r#"{"type":"member","domain":"default","name":"root","deps":[]}"#,
        r#"{"type":"member","domain":"isolated","name":"fz","deps":["libfuzzer-sys 0.4"]}"#,
        r#"{"type":"member","domain":"fuzz","name":"tools","deps":[]}"#,
        r#"{"type":"record","domain":"isolated","id":"libfuzzer-sys 0.4","name":"libfuzzer-sys","version":"0.4.13","source":{"registry":"crates-io"},"checksum":null,"deps":[]}"#,
    ];
    let view = read(&(lines.join("\n") + "\n")).unwrap();
    let (names, settings, held) = (names(), Settings::default(), HeldLock::default());
    let inputs = Inputs {
        names: &names.read(),
        settings: &settings,
        test: &TestSettings::default(),
        profiles: &[],
        domains: &[],
        solutions: false,
        release: None,
        held: &held,
        unpublished: &[],
    };
    let files = export(&view, &inputs, &[]).unwrap().files;
    let paths: Vec<&str> = files.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(paths, ["Cargo.lock", "Cargo.toml", "tools/Cargo.toml"]);
    let manifest = &files[1].1;
    assert!(
        manifest.contains("members = [\"tools\"]\n") && manifest.contains("exclude = [\"fuzz\"]\n"),
        "{manifest}"
    );
    let lock = "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n\
                [[package]]\nname = \"root\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"tools\"\nversion = \"0.1.0\"\n";
    assert_eq!(files[0].1, lock);
}

/// Contract (promise 11.22): a package of cargo-fuzz that is a member of the root workspace, as the fuzz packages of
/// wasmtime are, stays a member of the export, with each fuzz crate as the `[[bin]]` of cargo-fuzz (`test = false`,
/// `doc = false`) and each dependency of it, so the root `Cargo.lock` keeps it. No line says that the export leaves out
/// its fuzz crate, and the `deps` of that crate go to the package. Catches the export of wasmtime (2026-12-02), which
/// left out its 4 fuzz packages and their 45 lines of `Cargo.lock`, and the lines of the native view of the package. Oracle: the `Cargo.toml` that
/// `cargo fuzz init` writes, and the format of `Cargo.lock`, by hand.
#[test]
fn the_export_keeps_a_cargo_fuzz_member_of_the_root_workspace() {
    let lines = [
        r#"{"type":"view","root":"/r","store":"/s"}"#,
        r#"{"type":"workspace","members":["fuzz"]}"#,
        r#"{"type":"package","name":"fz","dir":"fuzz","domain":"default","version":"0.0.0","publish":[],"edition":"2021","metadata":{"cargo-fuzz":true},"crates":[{"name":"parse","kind":"fuzz","path":"fuzz_targets/parse.rs","edition":"2021"}],"deps":[{"name":"libfuzzer-sys","class":"normal","crate":"parse","target":{"external":{"name":"libfuzzer-sys","version":"^0.4","source":{"registry":"crates-io"}}}}]}"#,
        r#"{"type":"member","domain":"default","name":"fz","deps":["libfuzzer-sys 0.4"]}"#,
        r#"{"type":"record","domain":"default","id":"libfuzzer-sys 0.4","name":"libfuzzer-sys","version":"0.4.13","source":{"registry":"crates-io"},"checksum":null,"deps":[]}"#,
    ];
    let view = read(&(lines.join("\n") + "\n")).unwrap();
    let (names, settings, held) = (names(), Settings::default(), HeldLock::default());
    let inputs = Inputs {
        names: &names.read(),
        settings: &settings,
        test: &TestSettings::default(),
        profiles: &[],
        domains: &[],
        solutions: false,
        release: None,
        held: &held,
        unpublished: &[],
    };
    let exported = export(&view, &inputs, &[]).unwrap();
    // The `[[bin]]` stays, so no line says that the export leaves it out. Its `deps` go to each crate of the package.
    let lines: Vec<(&str, &str)> = (exported.lines.iter())
        .map(|line| (line.code, line.message.as_str()))
        .collect();
    assert_eq!(
        lines,
        [(
            "SR3004",
            "`fuzz/subrosa.toml`: Cargo reads the `deps` of the crate `parse` with another meaning"
        )]
    );
    let files = exported.files;
    let file = |name: &str| (files.iter().find(|(path, _)| path == name)).map(|(_, text)| text.as_str());
    let member = file("fuzz/Cargo.toml").unwrap_or_default();
    let bin =
        "\n[[bin]]\nname = \"parse\"\npath = \"fuzz_targets/parse.rs\"\ntest = false\ndoc = false\nbench = false\n";
    assert!(member.contains(bin) && member.contains("libfuzzer-sys"), "{member}");
    assert!(
        file("Cargo.toml")
            .unwrap_or_default()
            .contains("members = [\"fuzz\"]\n")
    );
    let lock = "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n\
                [[package]]\nname = \"fz\"\nversion = \"0.0.0\"\ndependencies = [\n \"libfuzzer-sys\",\n]\n\n\
                [[package]]\nname = \"libfuzzer-sys\"\nversion = \"0.4.13\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
    assert_eq!(file("Cargo.lock"), Some(lock));
}

/// Contract (promise 11.22): the export keeps a `Cargo.lock` that binds its packages also when a member, a registry
/// package, and two Git packages share a name and a version. Cargo then writes the source of a package in each
/// dependency on it, without the commit of a Git source, and `name version` names the member. An export that writes the
/// file gives the packages in the order of Cargo. Catches the export of tracing (2026-12-02): the member `tracing`
/// 0.1.44 beside the registry `tracing` 0.1.44 made the dependency `tracing 0.1.44` name no package, so the export wrote
/// the file again with a third header line, `version = 3`. Catches a dependency with a commit, and a Git package before
/// the registry: Cargo and the export then write the file again in turn. Oracle: the order that Cargo 1.102 gives to
/// these sources, in the format of `Cargo.lock` 2, by hand: no `version` line.
#[test]
fn the_export_keeps_a_cargo_lock_whose_packages_share_a_name_and_a_version() {
    let registry = "registry+https://github.com/rust-lang/crates.io-index";
    let git = "git+https://github.com/o/app";
    let (a, commit) = ("a".repeat(64), "c".repeat(40));
    let fork = |alias: &str, kind: &str, value: &str| {
        format!(
            r#"{{"name":"{alias}","class":"normal","target":{{"external":{{"name":"app","version":null,"source":{{"git":"https://github.com/o/app","{kind}":"{value}"}}}}}}}}"#
        )
    };
    let forked = |kind: &str, value: &str| {
        format!(
            r#"{{"type":"record","domain":"default","id":"app 0.1 (git https://github.com/o/app {kind} {value})","name":"app","version":"0.1.0","source":{{"git":"https://github.com/o/app","{kind}":"{value}"}},"checksum":null,"revision":"sha1:{commit}","deps":[]}}"#
        )
    };
    let lines = [
        r#"{"type":"view","root":"/r","store":"/s"}"#.to_owned(),
        r#"{"type":"workspace","members":["app"]}"#.to_owned(),
        format!(
            r#"{{"type":"package","name":"root","dir":"","domain":"default","version":"0.1.0","publish":[],"edition":"2021","crates":[{{"name":"root","kind":"lib","path":"src/lib.rs","edition":"2021"}}],"deps":[{{"name":"app","class":"normal","target":{{"member":"app"}}}},{},{}]}}"#,
            fork("next", "branch", "next"),
            fork("old", "tag", "v1")
        ),
        r#"{"type":"package","name":"app","dir":"app","domain":"default","version":"0.1.0","publish":[],"edition":"2021","crates":[{"name":"app","kind":"lib","path":"src/lib.rs","edition":"2021"}],"deps":[{"name":"base","class":"normal","target":{"external":{"name":"base","version":"^1","source":{"registry":"crates-io"}}}}]}"#
            .to_owned(),
        r#"{"type":"member","domain":"default","name":"root","deps":["app 0.1 (git https://github.com/o/app branch next)","app 0.1 (git https://github.com/o/app tag v1)"]}"#
            .to_owned(),
        r#"{"type":"member","domain":"default","name":"app","deps":["base 1"]}"#.to_owned(),
        format!(
            r#"{{"type":"record","domain":"default","id":"base 1","name":"base","version":"1.0.0","source":{{"registry":"crates-io"}},"checksum":"sha256:{a}","deps":["app 0.1"]}}"#
        ),
        format!(
            r#"{{"type":"record","domain":"default","id":"app 0.1","name":"app","version":"0.1.0","source":{{"registry":"crates-io"}},"checksum":"sha256:{a}","deps":[]}}"#
        ),
        forked("branch", "next"),
        forked("tag", "v1"),
    ];
    let view = read(&(lines.join("\n") + "\n")).unwrap();
    let held = format!(
        "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\n\
         [[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"base\",\n]\n\n\
         [[package]]\nname = \"app\"\nversion = \"0.1.0\"\nsource = \"{registry}\"\nchecksum = \"{a}\"\n\n\
         [[package]]\nname = \"app\"\nversion = \"0.1.0\"\nsource = \"{git}?tag=v1#{commit}\"\n\n\
         [[package]]\nname = \"app\"\nversion = \"0.1.0\"\nsource = \"{git}?branch=next#{commit}\"\n\n\
         [[package]]\nname = \"base\"\nversion = \"1.0.0\"\nsource = \"{registry}\"\nchecksum = \"{a}\"\n\
         dependencies = [\n \"app 0.1.0 ({registry})\",\n]\n\n\
         [[package]]\nname = \"root\"\nversion = \"0.1.0\"\ndependencies = [\n \"app 0.1.0\",\n \
         \"app 0.1.0 ({git}?tag=v1)\",\n \"app 0.1.0 ({git}?branch=next)\",\n]\n"
    );
    let names = names();
    let exported = |held: &str| {
        let [lock] = export_files(&view, &names, &Settings::default(), held, ["Cargo.lock"]);
        lock
    };
    assert_eq!(exported(&held), held);
    assert_eq!(
        exported(""),
        held.replacen("[[package]]", "version = 4\n\n[[package]]", 1)
    );
}
