//! End-to-end `sr build --plan`, `sr check --plan`, and `sr why feature` on a copy of `tests/fixtures/plan`. Machine
//! values print as `<host>`, `<id>`, `<key>`, and `#package` for the hex of a unit ID.

use std::{fs, path::Path, process::Output};

use crate::support::{cargo, pinned, scratch, unwaited};

/// External Cargo clients locate a runnable binary, identify a cache hit, and receive rustc errors as JSON.
/// Maturin requests the cached binary with `cargo rustc`. The invalid source has a literal type mismatch, E0308.
/// A profiler reads the debug level, which Cargo gives as 0, 1, 2 or the name of a line-only level. A step of CI starts
/// each test program that `executable` names (the Cargo book, Build scripts and external tools: null only for no program).
#[test]
fn cargo_build_messages_name_the_artifact_and_report_compiler_failure() {
    let fixture = Scratch::new("cargo-build-messages");
    let root = fixture.read("subrosa.toml");
    fixture.write(
        "subrosa.toml",
        &root.replace(r#"debug = "none""#, r#"debug = "line-tables""#),
    );
    let executable = |messages: &str, target: &str| {
        let line = messages.lines().find(|line| line.contains(target)).unwrap();
        let mut record = subrosa::format::json::Reader::new(line.as_bytes()).unwrap();
        while let Some(event) = record.next_event().unwrap() {
            if matches!(event, subrosa::format::json::Event::Key(key) if key.raw() == "executable") {
                break;
            }
        }
        fs::canonicalize(record.next_string::<String>().unwrap()).unwrap()
    };
    let args = ["build", "--message-format=json", "--package", "app", "--bin", "app"];
    for fresh in [false, true] {
        let mut command = args;
        if fresh {
            command[0] = "rustc";
        }
        let built = fixture.sr(&command);
        let messages = String::from_utf8(built.stdout).unwrap();
        assert_eq!(
            built.status.code(),
            Some(0),
            "{messages}{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let app = messages
            .lines()
            .find(|line| line.contains(r#""name":"app","kind":["bin"]"#))
            .unwrap();
        assert!(app.contains(r#""reason":"compiler-artifact""#), "{app}");
        assert!(app.contains(r#""debuginfo":"line-tables-only""#), "{app}");
        assert!(app.ends_with(&format!(r#""fresh":{fresh}}}"#)), "{app}");
        let binary = fixture
            .0
            .join("target/debug")
            .join(format!("app{}", std::env::consts::EXE_SUFFIX));
        assert_eq!(
            executable(&messages, r#""kind":["bin"]"#),
            fs::canonicalize(binary).unwrap()
        );
        assert_eq!(
            messages.lines().last(),
            Some(r#"{"reason":"build-finished","success":true}"#)
        );
    }
    let tests = fixture.sr(&["build", "--message-format=json", "--package", "app", "--kind", "test"]);
    let program = executable(&String::from_utf8(tests.stdout).unwrap(), r#""kind":["test"]"#);
    let ran = std::process::Command::new(program).output().unwrap();
    assert!(String::from_utf8(ran.stdout).unwrap().contains("running 0 tests"));
    fixture.write("app/src/main.rs", "fn main() { let _: u32 = false; }");
    let failed = fixture.sr(&args);
    assert_eq!(failed.status.code(), Some(101));
    let messages = String::from_utf8(failed.stdout).unwrap();
    assert!(
        messages
            .lines()
            .any(|line| line.contains(r#""reason":"compiler-message""#)
                && line.contains(r#""name":"app","kind":["bin"]"#)
                && line.contains(r#""code":"E0308""#)),
        "{messages}"
    );
    assert_eq!(
        messages.lines().last(),
        Some(r#"{"reason":"build-finished","success":false}"#)
    );
}

/// A copy of the fixture whose root names the pinned toolchain, and its state, removed on drop.
struct Scratch(scratch::Scratch);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = scratch::Scratch::new(name).unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plan");
        for path in [
            "subrosa.toml",
            "app/subrosa.toml",
            "app/src/main.rs",
            "app/tests/main.rs",
            "util/subrosa.toml",
            "util/src/lib.rs",
        ] {
            fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
            fs::copy(fixture.join(path), dir.join(path)).unwrap();
        }
        let pin = pinned::channel();
        let root = fs::read_to_string(dir.join("subrosa.toml")).unwrap();
        fs::write(
            dir.join("subrosa.toml"),
            format!("{root}\n[toolchain]\nchannel = \"{pin}\"\n"),
        )
        .unwrap();
        Self(dir)
    }

    fn write(&self, path: &str, text: &str) {
        fs::create_dir_all(self.0.join(path).parent().unwrap()).unwrap();
        fs::write(self.0.join(path), text).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.0.join(path)).unwrap().replace("\r\n", "\n")
    }

    fn sr(&self, args: &[&str]) -> Output {
        let store = format!("store={}", self.0.join("store").display());
        let mut command = crate::support::sr(&self.0);
        command.args(["--set", &store]);
        for (key, value) in pinned::keys(pinned::channel(), pinned::sysroot()) {
            command.args(["--set", &format!("{key}={value}")]);
        }
        command.args(args);
        cargo::host(&mut command);
        command.output().unwrap()
    }

    /// The stdout of a run that succeeds, with machine values replaced.
    fn stdout(&self, args: &[&str]) -> String {
        let output = self.sr(args);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        // Each full digest first, then the parts of unit IDs that invocations hold.
        let digest = |text: &str, marker: &str, name: &str| -> String {
            (text.split(marker).enumerate())
                .map(|(index, part)| match (index, part.get(64..)) {
                    (0, _) | (_, None) => part.to_owned(),
                    (_, Some(rest)) => format!("{name}{rest}"),
                })
                .collect()
        };
        let mut text = digest(&text, "\"id\":\"b3:", "\"id\":\"<id>");
        text = digest(&text, "\"key\":\"b3:", "\"key\":\"<key>");
        text = digest(&text, "key b3:", "key <key>");
        let json = String::from_utf8(self.sr(&["build", "--plan", "--format", "json"]).stdout).unwrap();
        for unit in json.lines().filter(|line| line.contains("\"type\":\"unit\"")) {
            let field = |name: &str| {
                unit.split(&format!("\"{name}\":\""))
                    .nth(1)
                    .unwrap()
                    .split('"')
                    .next()
                    .unwrap()
            };
            text = text.replace(field("triple"), "<host>");
            text = text.replace(field("id").get(3..19).unwrap(), &format!("#{}", field("package")));
        }
        text
    }
}

const ENV: &str = "[\"CARGO_PKG_AUTHORS\",\"\"],[\"CARGO_PKG_DESCRIPTION\",\"\"],[\"CARGO_PKG_HOMEPAGE\",\"\"],\
                   [\"CARGO_PKG_LICENSE\",\"\"],[\"CARGO_PKG_LICENSE_FILE\",\"\"]";
const VERSION: &str = "[\"CARGO_PKG_README\",\"\"],[\"CARGO_PKG_REPOSITORY\",\"\"],[\"CARGO_PKG_RUST_VERSION\",\"\"],\
                       [\"CARGO_PKG_VERSION\",\"0.0.0\"],[\"CARGO_PKG_VERSION_MAJOR\",\"0\"],\
                       [\"CARGO_PKG_VERSION_MINOR\",\"0\"],[\"CARGO_PKG_VERSION_PATCH\",\"0\"],\
                       [\"CARGO_PKG_VERSION_PRE\",\"\"],[\"CARGO_PRIMARY_PACKAGE\",\"1\"]";
/// The `uncached` field of a compile of a member in `dev`, which is incremental.
const INCREMENTAL: &str = "\"an incremental compile reads the private state of its slot\"";
/// The JSON arguments of a member compile, which reports its unused externs under the level that subrosa owns.
const ARGS: &str = "\"--error-format=json\",\"--json=diagnostic-rendered-ansi,artifacts,future-incompat,unused-externs-silent\",\
                    \"--force-warn\",\"unused_crate_dependencies\"";
/// The arguments that link with the lld of the toolchain: through the C driver on Linux, and as the linker with MSVC,
/// where the registered program takes a private role.
const LLD: &str = if cfg!(target_os = "linux") {
    "\"-C\",\"link-arg=-B{sysroot}/lib/rustlib/<host>/bin/gcc-ld\",\"-C\",\"link-arg=-fuse-ld=lld\","
} else if cfg!(target_env = "msvc") {
    "\"-C\",\"linker={cargo}\",\"-C\",\"link-arg=--sr-msvc-linker\","
} else {
    ""
};
const CODEGEN: &str = "\"-C\",\"opt-level=0\",\"-C\",\"debuginfo=0\",\"-C\",\
                       \"panic=unwind\",\"-C\",\"debug-assertions=on\",\"-C\",\"overflow-checks=on\",\"-C\",\
                       \"embed-bitcode=no\",\"-C\",\"strip=debuginfo\"";

/// Contract: `sr build --plan --format json` prints a record for each unit, then for each action, with
/// symbols in braces. `util` takes `fast` from the feature `fast` of `app`, and `app` links it. The library that
/// needs nothing has its key. The binary waits for the library and starts the linker. Both use private incremental
/// state. On Linux and with MSVC the binary links with the lld of the toolchain. `app` takes the lints of the root,
/// and the `dead_code` of `util` replaces the root lint of that tool and name. With `-p app`, `util` is no root, and
/// its compile takes no `CARGO_PRIMARY_PACKAGE`. Stderr stays empty. Catches lost record
/// fields, ignored request options, and unrequested primary members. Catches member lints replacing unrelated root
/// lints or failing to replace matching ones. Also catches symbols rendered as paths and summaries in JSON mode.
/// Oracle: the native manifest, the lowering, the action graph, and the plan output, by hand. A relative crate root
/// takes the separator of the host, as Cargo gives it, and a record escapes a `\`.
#[test]
fn a_plan_prints_its_units_and_actions_as_records() {
    let scratch = Scratch::new("records");
    let separator = std::path::MAIN_SEPARATOR.escape_default();
    let lines: Vec<String> = scratch
        .stdout(&["build", "--plan", "--format", "json"])
        .lines()
        // `a_fresh_resolve_reports_its_time` checks the record of the resolve that the plan runs first.
        .filter(|line| !line.starts_with(r#"{"type":"resolve","#))
        .map(str::to_owned)
        .collect();
    let util = "{\"type\":\"unit\",\"index\":0,\"id\":\"<id>\",\"package\":\"util\",\"crate\":\"util\",\"kind\":\"lib\",\
                \"role\":\"target\",\"triple\":\"<host>\",\"test\":false,\"root\":true,\"features\":[{\"name\":\"fast\",\
                \"cause\":{\"package\":\"app\",\"entry\":\"util\",\"feature\":\"fast\"}}],\"cfg\":[],\"inputs\":[]}";
    let app = "{\"type\":\"unit\",\"index\":1,\"id\":\"<id>\",\"package\":\"app\",\"crate\":\"app\",\"kind\":\"bin\",\
               \"role\":\"target\",\"triple\":\"<host>\",\"test\":false,\"root\":true,\"features\":[{\"name\":\
               \"default\",\"cause\":\"request\"},{\"name\":\"fast\",\"cause\":{\"feature\":\"default\"}}],\"cfg\":[],\
               \"inputs\":[{\"link\":\"util\",\"unit\":0}]}";
    let library = format!(
        "{{\"type\":\"action\",\"index\":0,\"unit\":0,\"run\":false,\"program\":\"{{rustc}}\",\"dir\":\"{{root}}\",\
         \"args\":[\"--crate-name\",\"util\",\"--edition=2024\",\"util{separator}src{separator}lib.rs\",{ARGS},\"--crate-type\",\"lib\",\
         \"--emit=dep-info,metadata,link\",\"-C\",\"embed-metadata=no\",{CODEGEN},\"--cfg\",\"feature=\\\"fast\\\"\",\"--check-cfg\",\
         \"cfg(docsrs,test)\",\"--check-cfg\",\"cfg(feature, values(\\\"fast\\\", \\\"small\\\"))\",\"-C\",\"metadata=#util\",\"-C\",\
         \"extra-filename=-#util\",\"--out-dir\",\"{{out}}\",\"-C\",\"incremental={{incremental}}\",\"--target\",\
         \"<host>\",\"--warn=dead_code\",\
         \"--warn=unsafe_code\",\"-Zremap-cwd-prefix=.\"],\
         \"env\":[[\"CARGO\",\"{{cargo}}\"],[\"CARGO_CRATE_NAME\",\"util\"],[\"CARGO_MANIFEST_DIR\",\"{{root}}/util\"],\
         [\"CARGO_MANIFEST_PATH\",\"{{root}}/util/subrosa.toml\"],{ENV},[\"CARGO_PKG_NAME\",\"util\"],{VERSION}],\
         \"needs\":[],\"key\":\"<key>\",\"reads\":\"{{root}}/util\",\"processes\":false,\"uncached\":{INCREMENTAL}}}"
    );
    let binary = format!(
        "{{\"type\":\"action\",\"index\":1,\"unit\":1,\"run\":false,\"program\":\"{{rustc}}\",\"dir\":\"{{root}}\",\
         \"args\":[\"--crate-name\",\"app\",\"--edition=2024\",\"app{separator}src{separator}main.rs\",{ARGS},\"--crate-type\",\"bin\",\
         \"--emit=dep-info,link\",{CODEGEN},{LLD}\"--cfg\",\"feature=\\\"default\\\"\",\"--cfg\",\"feature=\\\"fast\\\"\",\
         \"--check-cfg\",\"cfg(docsrs,test)\",\"--check-cfg\",\"cfg(feature, values(\\\"default\\\", \\\"fast\\\"))\",\"-C\",\"metadata=#app\",\"--out-dir\",\"{{out}}\",\
         \"-C\",\"incremental={{incremental}}\",\"--target\",\"<host>\",\"-L\",\"dependency={{closure}}\",\"--extern\",\"util={{output:0}}/libutil-#util.rmeta\",\"--extern\",\"util={{output:0}}/libutil-#util.rlib\",\
         \"--allow=dead_code\",\"--warn=unsafe_code\",\"-Zremap-cwd-prefix=.\"],\
         \"env\":[[\"CARGO\",\"{{cargo}}\"],[\"CARGO_BIN_NAME\",\"app\"],[\"CARGO_CRATE_NAME\",\"app\"],\
         [\"CARGO_MANIFEST_DIR\",\"{{root}}/app\"],[\"CARGO_MANIFEST_PATH\",\"{{root}}/app/subrosa.toml\"],{ENV},\
         [\"CARGO_PKG_NAME\",\"app\"],{VERSION}],\"needs\":[{{\"action\":0,\"artifact\":\"library\"}}],\"key\":null,\
         \"reads\":\"{{root}}/app\",\"processes\":true,\"uncached\":{INCREMENTAL}}}"
    );
    assert_eq!(
        lines,
        [util.to_owned(), app.to_owned(), library.clone(), binary.clone()]
    );
    scratch.stdout(&["lock"]);
    // A member that the request does not name is no root, and its compile is not primary.
    let named: Vec<String> = scratch
        .stdout(&["build", "--plan", "--format", "json", "-p", "app"])
        .lines()
        .map(str::to_owned)
        .collect();
    let util = util.replace("\"root\":true", "\"root\":false");
    let library = library.replace(",[\"CARGO_PRIMARY_PACKAGE\",\"1\"]", "");
    assert_eq!(named, [util, app.to_owned(), library, binary]);
    let json = scratch.sr(&["build", "--plan", "--format", "json"]);
    assert_eq!(String::from_utf8_lossy(&json.stderr), "");
}

/// Contract: a compile-fail case compiles as trybuild compiles it: with the crate name `trybuild000`, and with no
/// incremental state, as trybuild sets `CARGO_INCREMENTAL=0`. The library of its package keeps its incremental state.
/// The case takes its absolute path, as Cargo gives it to trybuild, below the symbol of the root, and the root takes
/// the marker `<sr-root>`, so its key holds no absolute path. The library keeps its relative path and the remap of the
/// root to `.`. Catches a case that compiles with incremental state, whose spans then take the item that holds them, so
/// that rustc gives a label of the case as a note of its own. Catches a case with a relative path, and a remap that
/// does not name the marker. Oracle: trybuild 1.0.122 (`src/cargo.rs`, `src/expand.rs`) and the rules of incremental
/// slots and compile-fail cases, by hand.
#[test]
fn a_compile_fail_case_compiles_with_no_incremental_state() {
    let scratch = Scratch::new("ui-incremental");
    let manifest = scratch.read("util/subrosa.toml") + "\n[crates.ui]\nkind = \"ui\"\nfail = [\"tests/ui/*.rs\"]\n";
    scratch.write("util/subrosa.toml", &manifest);
    scratch.write("util/tests/ui/case.rs", "fn main() {}\n");
    let plan = scratch.stdout(&["build", "--kind", "test", "--plan", "--format", "json", "-p", "util"]);
    let action = |file: &str| {
        (plan.lines())
            .find(|line| line.starts_with("{\"type\":\"action\"") && line.contains(file))
            .unwrap_or_default()
    };
    let separator = std::path::MAIN_SEPARATOR.escape_default();
    let (case, library) = (
        action("\"{root}/util/tests/ui/case.rs\""),
        action(&format!("\"util{separator}src{separator}lib.rs\"")),
    );
    assert_eq!(
        (
            case.contains("\"--crate-name\",\"trybuild000\","),
            case.contains("incremental="),
            case.contains("\"--remap-path-prefix={root}=<sr-root>\""),
            library.contains("\"-C\",\"incremental={incremental}\""),
            library.contains("\"-Zremap-cwd-prefix=.\""),
        ),
        (true, false, true, true, true),
        "{plan}"
    );
}

/// Contract: a crate of an independent workspace links a member of another workspace by its path. When all else is
/// equal, the two workspaces have one library, with the lints and the manifest of the member. The crate has a library
/// of its own when a feature or a setting differs, when the request reaches no member, and for a compile-fail case.
/// Catches a second compile of a library for its fuzz crates. Catches a library that loses the lints of the member
/// because the request reached the other crate first. Catches a compile-fail case whose messages lose the name of a
/// path package. Oracle: the manifests, by hand. A path package has its `Cargo.toml`, and `dev` optimizes it.
#[test]
fn a_member_that_another_workspace_links_by_its_path_is_one_unit() {
    let scratch = Scratch::new("by-path");
    let root = scratch.read("subrosa.toml").replace("\"util\"]", "\"util\", \"fuzz\"]");
    scratch.write(
        "subrosa.toml",
        &format!("{root}\n[domains.fuzz]\nroot = \"fuzz\"\nmembers = [\"fuzz\"]\n"),
    );
    let util = "[package]\nname = \"util\"\nversion = \"1.0.0\"\nedition = \"2024\"\n\n[features]\nfast = []\n";
    scratch.write("util/subrosa.toml", util);
    // `sr export` names the type of each library.
    scratch.write("util/Cargo.toml", &format!("{util}\n[lib]\ncrate-type = [\"lib\"]\n"));
    scratch.write(
        "fuzz/subrosa.toml",
        "[package]\nname = \"fuzz\"\n\n[deps]\nutil = { path = \"../util\", features = [\"fast\"] }\n\n\
         [crates.ui]\nkind = \"ui\"\nfail = [\"tests/ui/*.rs\"]\n",
    );
    scratch.write("fuzz/src/main.rs", "fn main() {}\n");
    scratch.write("fuzz/tests/ui/case.rs", "fn main() {}\n");
    // The manifest of each library `util` of a plan, sorted.
    let manifests = |args: &str| -> Vec<&str> {
        let args: Vec<&str> = "build --plan --format json".split(' ').chain(args.split(' ')).collect();
        let output = scratch.sr(&args);
        let plan = String::from_utf8(output.stdout).unwrap();
        let mut found: Vec<_> = (plan.lines())
            .filter(|line| line.contains("\"--crate-name\",\"util\""))
            .map(|line| match line.contains("\"{root}/util/subrosa.toml\"") {
                true => "subrosa.toml",
                false => "Cargo.toml",
            })
            .collect();
        found.sort_unstable();
        found
    };
    for (args, libraries) in [
        ("--release", &["subrosa.toml"][..]),
        ("--release -p app -p fuzz", &["subrosa.toml"]),
        ("--release -p fuzz -p app", &["subrosa.toml"]),
        ("--release -p fuzz", &["Cargo.toml"]),
        ("--release --no-default-features", &["Cargo.toml", "subrosa.toml"]),
        ("--profile dev", &["Cargo.toml", "subrosa.toml"]),
        ("--release --kind test -p app -p fuzz", &["Cargo.toml", "subrosa.toml"]),
    ] {
        assert_eq!(manifests(args), libraries, "{args}");
    }
}

/// Contract: a package that two domains use gets in each one only the features that the members of that domain request.
/// Here `util` takes the program of the domain `gen` as a file, and that program requests `loud` of `words`. Catches
/// `loud` in the build script of `app`: the `nightly` feature of a generator then reaches a crate for the stable compiler.
/// Oracle: the manifests, by hand.
#[test]
fn a_domain_gets_no_feature_from_a_program_of_another_domain() {
    let scratch = Scratch::new("domain-features");
    let root = scratch.read("subrosa.toml").replace("\"util\"]", "\"util\", \"gen\"]");
    scratch.write(
        "subrosa.toml",
        &format!("{root}\n[domains.gen]\nroot = \"gen\"\nmembers = [\"gen\"]\n"),
    );
    let words = "[package]\nname = \"words\"\nversion = \"1.0.0\"\nedition = \"2024\"\n\n[features]\nloud = []\n";
    scratch.write("words/Cargo.toml", words);
    scratch.write("words/src/lib.rs", "");
    scratch.write(
        "gen/subrosa.toml",
        "[package]\nname = \"gen\"\n\n[deps]\nwords = { path = \"../words\", features = [\"loud\"] }\n",
    );
    scratch.write("gen/src/main.rs", "fn main() {}\n");
    for (member, entry) in [
        ("util", "gen = { artifact = \"bin\" }"),
        ("app", "words = { path = \"../words\" }"),
    ] {
        let manifest = format!("{member}/subrosa.toml");
        scratch.write(
            &manifest,
            &format!("{}\n[build-deps]\n{entry}\n", scratch.read(&manifest)),
        );
        scratch.write(&format!("{member}/build.rs"), "fn main() {}\n");
    }
    let plan = scratch.stdout(&["build", "--plan", "--explain", "-p", "app"]);
    let mut features: Vec<&str> = (plan.lines())
        .filter_map(|line| Some(line.split_once(" words/words lib host <host> ")?.1))
        .collect();
    features.sort_unstable();
    assert_eq!(features, ["[]", "[loud (the entry `words` of `gen` requests it)]"]);
}

/// Contract: a target specification file is SR0004. `sr check --plan` prints each unit
/// and each action for people, and its summary line ends stderr. `--kind` selects the root
/// crates: `app` is no root, so `util` lacks `fast`. `--explain` adds the cause of each feature, and the needs, key,
/// and environment of each action. A test finds the binary of its package at `{exe:2}`. `sr why feature` prints the
/// chain of causes to the request, through the unit of the package that has the feature. `--features` takes a list
/// for the root packages, also with a space after a comma as Cargo takes it, and a feature that no unit has is SR4003. Catches target-specification reads, check-mode
/// libraries, lost `--kind` or `--features`, missing summaries, and explanations without `--explain`. Catches
/// incorrect separators and symbols without units. Catches cause chains ending early, naming incorrect packages, or
/// switching to same-name dependency features. Oracle: the plan output rules.
#[test]
fn plans_print_for_people_and_explain_each_feature() {
    let scratch = Scratch::new("people");
    let output = scratch.sr(&["build", "--plan", "--target", "foo.json"]);
    assert_eq!(output.status.code(), Some(2));
    let error = "error[SR0004]: `foo.json` is not the name of a built-in target\n";
    assert!(String::from_utf8_lossy(&output.stderr).starts_with(error));
    let checked = scratch.stdout(&["check", "--plan", "--kind", "lib"]);
    let mut lines = checked.lines();
    assert_eq!(lines.next(), Some("unit 0 util/util lib target <host> root []"));
    let action = lines.next().unwrap();
    assert!(
        action.starts_with("action 0 util/util lib target <host>: {rustc} --crate-name util"),
        "{action}"
    );
    assert!(action.contains(" --emit=dep-info,metadata -C "), "{action}");
    assert_eq!(lines.next(), None);
    let summary = String::from_utf8(scratch.sr(&["check", "--plan", "--kind", "lib"]).stderr).unwrap();
    assert!(
        summary.starts_with("Finished plan in ") && summary.ends_with(" · 1 unit, 1 action\n"),
        "{summary}"
    );
    let explained = scratch.stdout(&["build", "--plan", "--explain", "--kind", "test", "-p", "app"]);
    #[expect(clippy::literal_string_with_formatting_args, reason = "`{exe:2}` is a symbol")]
    let test = "\n  needs [0 library] key pending\n  in {root} env CARGO={cargo} CARGO_BIN_EXE_app={exe:2} CARGO_CRATE_NAME=app ";
    for part in [
        "unit 0 util/util lib target <host> [fast (feature `fast` of `app` writes `util/…`)]\n",
        "\nunit 1 app/app bin test target <host> root [default (the request enables it), fast (feature `default` \
         enables it)]\n",
        "\n  needs [] key <key>\n  in {root} env CARGO={cargo} CARGO_CRATE_NAME=util CARGO_MANIFEST_DIR={root}/util ",
        test,
    ] {
        assert!(explained.contains(part), "{part}\n{explained}");
    }
    assert_eq!(
        scratch.stdout(&["why", "feature", "util/fast"]),
        "util/util lib target <host> has `fast`\n  because feature `fast` of `app` writes `util/…`\n  because feature \
         `default` enables it\n  because the request enables it\n"
    );
    assert_eq!(
        scratch.stdout(&[
            "why",
            "feature",
            "util/fast",
            "--no-default-features",
            "--features",
            "app/fast, util/small"
        ]),
        "util/util lib target <host> has `fast`\n  because feature `fast` of `app` writes `util/…`\n  because the \
         request enables it\n"
    );
    let forwarded = scratch.stdout(&[
        "build",
        "--plan",
        "-p",
        "app",
        "--no-default-features",
        "--features",
        "util/small",
    ]);
    assert!(forwarded.contains("util/util lib target <host> [small]"), "{forwarded}");
    let missing = scratch.sr(&["why", "feature", "util/slow"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&missing.stderr)
            .contains("error[SR4003]: no unit of the plan has the feature `util/slow`")
    );
}

/// Contract: a query takes only the name of a built-in target, and the pinned toolchain lists its capabilities in
/// order. Catches rejected target names, accepted target files, and reversed capability lists. Oracle: the toolchain
/// rules and the platform conditions.
#[test]
fn queries_take_a_built_in_target_and_list_the_capabilities() {
    let scratch = Scratch::new("capabilities");
    for target in ["", "custom.json", "a/b"] {
        let output = scratch.sr(&["query", "--target", target]);
        let message = format!("error[SR0004]: `{target}` is not the name of a built-in target\n");
        assert_eq!((output.status.code(), output.stdout), (Some(2), vec![]), "{target}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.starts_with(&message), "{stderr}");
    }
    let view = scratch.sr(&["query", "--target", "wasm32-unknown-unknown", "--format", "json"]);
    assert_eq!(view.status.code(), Some(0), "{view:?}");
    let stdout = String::from_utf8(view.stdout).unwrap();
    assert!(stdout.contains(",\"target\":\"wasm32-unknown-unknown\","), "{stdout}");
    let toolchain = scratch.sr(&["query", "toolchain", "--format", "json"]);
    assert_eq!(toolchain.status.code(), Some(0), "{toolchain:?}");
    let stdout = String::from_utf8(toolchain.stdout).unwrap();
    let derived = "\"capabilities\":[\"json-artifacts\",\"check-cfg\",\"unused-externs\",\"threads\",";
    assert!(stdout.contains(derived), "{stdout}");
}

/// A preview reports proposed lock changes without publishing them. A build publishes the changes.
/// Catches a preview that changes the following locked build and a failed build that loses lock diagnostics.
/// The path dependency changes buckets. The member path stays inside the workspace.
#[test]
fn only_the_build_publishes_planned_lock_changes() {
    let scratch = Scratch::new("lock");
    let vendored =
        |version: &str| format!("[package]\nname = \"vendored\"\nversion = \"{version}\"\nedition = \"2021\"\n");
    scratch.write("vendor/v/Cargo.toml", &vendored("0.1.2"));
    scratch.write("vendor/v/src/lib.rs", "");
    // A path that names a member names that member, so it is no requirement.
    let app = scratch
        .read("app/subrosa.toml")
        .replace("util = true", "util = { path = \"../util\" }");
    scratch.write("app/subrosa.toml", &app);
    let util = scratch.read("util/subrosa.toml");
    scratch.write(
        "util/subrosa.toml",
        &format!("{util}\n[deps]\nvendored = {{ path = \"../vendor/v\" }}\n"),
    );
    let lock = |bucket: &str, version: &str| {
        format!(
            "version = \"1.0\"\n\n[options]\nduplicates = \"deny-public\"\nmin-publish-age = \"1 week\"\n\n\
             [member.app]\ndir = \"app\"\n\n[member.util]\ndir = \"util\"\nrequires.deps = [\n \
             {{ key = \"deps.vendored\", path = \"vendor/v\" }},\n]\n\n\
             [package.\"vendored {bucket} (path vendor/v)\"]\nversion = \"{version}\"\n"
        )
    };
    let status = |args: &[&str]| {
        let output = scratch.sr(args);
        (
            output.status.code(),
            unwaited(&String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n")),
        )
    };
    let (code, stderr) = status(&["check", "--plan"]);
    let added = "Locked subrosa.lock: added vendored 0.1 (path vendor/v) 0.1.2\nFinished plan in ";
    assert_eq!((code, stderr.starts_with(added)), (Some(0), true), "{stderr}");
    assert!(!scratch.0.join("subrosa.lock").exists());
    scratch.stdout(&["lock"]);
    assert_eq!(scratch.read("subrosa.lock"), lock("0.1", "0.1.2"));
    let (code, stderr) = status(&["check", "--plan"]);
    assert_eq!(
        (code, stderr.starts_with("Finished plan in ")),
        (Some(0), true),
        "{stderr}"
    );

    scratch.write("vendor/v/Cargo.toml", &vendored("0.2.0"));
    let (code, stderr) = status(&["check", "--locked"]);
    let refused = "error[SR6008]: `subrosa.lock` needs a change, and `--locked` forbids it\n";
    assert_eq!((code, stderr.starts_with(refused)), (Some(1), true), "{stderr}");
    assert_eq!(scratch.read("subrosa.lock"), lock("0.1", "0.1.2"));
    let (code, stderr) = status(&["check"]);
    let moved = "Locked subrosa.lock: removed vendored 0.1 (path vendor/v) 0.1.2\n\
                 Locked subrosa.lock: added vendored 0.2 (path vendor/v) 0.2.0\ncheck        passed ";
    assert_eq!((code, stderr.starts_with(moved)), (Some(0), true), "{stderr}");
    assert_eq!(scratch.read("subrosa.lock"), lock("0.2", "0.2.0"));

    // The failed preview leaves the original bucket for the next build.
    let failing = [("0.2", "0.3", &["check", "--plan"][..]), ("0.2", "0.4", &["check"][..])];
    for (old, bucket, args) in failing {
        scratch.write("vendor/v/Cargo.toml", &vendored(&format!("{bucket}.0")));
        let (code, stderr) = status(&[args, &["--features", "nope"]].concat());
        let failed = format!(
            "Locked subrosa.lock: removed vendored {old} (path vendor/v) {old}.0\n\
             Locked subrosa.lock: added vendored {bucket} (path vendor/v) {bucket}.0\n\
             error[SR4003]: no root package declares the feature `nope`\n"
        );
        assert_eq!((code, stderr.starts_with(&failed)), (Some(1), true), "{stderr}");
    }
}

/// Contract: subrosa takes `--release`, `-r`, `-j`, `--jobs`, `-F`, and
/// `--workspace` with the meaning of Cargo. `--release` with `--profile` is SR0005. Each other flag of the Cargo table
/// is SR0002 with the way of subrosa. `-Z bindeps` is SR0008, and its help names artifact needs. Catches a kept spelling
/// read with another meaning, a flag of Cargo with no way of subrosa, and a `-Z` that names no gate taken. Oracle: the
/// Cargo table, by hand: `--release` plans the bytes of `--profile release`, `-j 2` sets `jobs` from
/// `--set`, and `--workspace -p app` takes each member, as Cargo 3960fa69b takes it.
#[test]
fn sr_takes_the_spelling_of_cargo_where_the_meaning_is_equal() {
    let scratch = Scratch::new("cargo");
    let release = scratch.stdout(&["build", "--plan", "--profile", "release"]);
    assert_eq!(scratch.stdout(&["build", "--plan", "--release"]), release);
    assert_eq!(scratch.stdout(&["build", "--plan", "-r"]), release);
    assert_eq!(
        scratch.stdout(&["check", "--plan", "-F", "util/small"]),
        scratch.stdout(&["check", "--plan", "--features", "util/small"])
    );
    assert_eq!(
        scratch.stdout(&["build", "--plan", "--workspace", "-p", "app"]),
        scratch.stdout(&["build", "--plan"])
    );
    for jobs in [&["-j", "2"][..], &["--jobs=2"]] {
        let config = scratch.stdout(&[&["query", "config", "--explain"][..], jobs].concat());
        assert!(config.contains("\njobs = \"2\"  # --set\n"), "{config}");
    }
    let usage = |args: &[&str]| {
        let output = scratch.sr(args);
        assert_eq!((output.status.code(), output.stdout), (Some(2), vec![]), "{args:?}");
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(
        usage(&["build", "--release", "--profile", "dev"]),
        "error[SR0005]: `--release` and `--profile` name two profiles\n  = help: give one of them\n"
    );
    assert_eq!(
        usage(&["build", "--message-format"]),
        "error[SR0003]: `--message-format` needs a value\n  = help: write `--message-format <format>`\n"
    );
    let forms = [
        ("--all", "--workspace"),
        (
            "--all-targets",
            "--kind lib --kind bin --kind test --kind bench --kind example",
        ),
        ("--benches", "--kind bench"),
        ("--bins", "--kind bin"),
        ("--examples", "--kind example"),
        ("--frozen", "--locked --offline"),
        ("--lib", "--kind lib"),
        ("--tests", "--kind test"),
        ("--unit-graph", "--plan"),
    ];
    let terminal = "subrosa sets its output from the terminal";
    let sentences = [
        ("--config", "`--set <key>=<value>` sets a machine key for the run"),
        ("--exclude", "name each member to take with `--package`"),
        (
            "--ignore-rust-version",
            "the `msrv` solution of `subrosa.lock` proves each `rust-version`",
        ),
        (
            "--keep-going",
            "a failure stops only the actions that need its output, and `--fail-fast` stops each action",
        ),
        ("--manifest-path", "run subrosa in the directory of the manifest"),
        ("--quiet", terminal),
        (
            "--target-dir",
            "subrosa keeps each output in its store, and copies each final file into `target/` of the root",
        ),
        (
            "--timings",
            "`sr query timings` shows where the time of the last build went, and `--trace <file>` writes a trace",
        ),
        ("--verbose", terminal),
        ("-q", terminal),
        ("-v", terminal),
    ];
    let mut ways: Vec<(&str, &str, String)> = (forms.iter())
        .map(|(flag, form)| {
            (
                "build",
                *flag,
                format!("subrosa writes the `{flag}` of Cargo as `{form}`"),
            )
        })
        .chain(
            (sentences.iter())
                .map(|(flag, way)| ("build", *flag, format!("subrosa takes no `{flag}` of Cargo: {way}"))),
        )
        .collect();
    // A command of subrosa that no command of Cargo has takes the forms of its own options.
    ways.push((
        "lock",
        "--frozen",
        "subrosa writes the `--frozen` of Cargo as `--locked --offline`".to_owned(),
    ));
    for (command, way) in [
        ("test", "`sr test` runs each test of the root packages"),
        ("bench", "`sr bench` runs each bench of the root packages"),
    ] {
        for flag in ["--all-targets", "--benches", "--bins", "--examples", "--lib", "--tests"] {
            ways.push((command, flag, format!("subrosa takes no `{flag}` of Cargo: {way}")));
        }
    }
    for (command, flag, way) in ways {
        let stderr = usage(&[command, flag]);
        let expected = format!("error[SR0002]: unknown option `{flag}` for `sr {command}`\n  = help: {way}\n");
        assert!(stderr.starts_with(&expected), "{stderr}");
    }
    assert_eq!(
        usage(&["-Z", "bindeps", "build", "--plan"]),
        "error[SR0008]: `-Z bindeps` names no gate of subrosa\n  = help: the `-Z bindeps` of Cargo: artifact needs are \
         native\n"
    );
}
