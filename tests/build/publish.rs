//! Packaging, verification, publication, and yanks.

use super::Scratch;
use super::TABLE;
use super::age;
use super::archived;
use super::cargo;
use super::json::Json;
use super::origin;
use super::packaged;
use super::publishable;
use super::registry;
use super::registry::Fault;
use super::registry::Registry;
use std::fs;
use std::process::Command;

/// Contract: the archive is a function of the files of the package alone. Two runs, a run
/// after a `touch` of each file, and a run with a new store give the same bytes, and so does each lane: the SHA-256 of
/// the `package` record is one literal. Catches the time of a file in its tar header, the entries in the order of a
/// listing, a time in the gzip header, a cached archive that fails to decode, and a warm receipt write. Oracle: the
/// contract, equal bytes, the query trace, the unchanged receipt stamp, and the format 2 literal, checked with C zlib.
#[test]
fn packaging_again_gives_the_same_bytes() {
    let scratch = Scratch::new("package-same");
    publishable(&scratch, "\"app\"");
    let sha256 = || {
        let output = scratch.sr(&["package", "-p", "app", "--format", "json"]);
        assert_eq!(output.status.code(), Some(0));
        packaged(&output.stdout, "sha256")
    };
    let first = sha256();
    assert_eq!(
        first,
        "57ea11fb03f16cae03fb86bb88be3790b8345c82b5cfa3e40bd463ce70c6222e"
    );
    assert_eq!(sha256(), first);
    let receipt = scratch
        .0
        .join("store/receipts-v1/package/app-0.1.0-57ea11fb03f16cae03fb86bb88be3790");
    age(&receipt);
    let modified = fs::metadata(&receipt).unwrap().modified().unwrap();
    let trace = scratch.0.with_extension("package-warm.json");
    let warm = scratch.sr(&[
        "--trace",
        trace.to_str().unwrap(),
        "package",
        "-p",
        "app",
        "--format",
        "json",
    ]);
    let spans = fs::read_to_string(&trace).unwrap();
    assert_eq!(
        (
            warm.status.code(),
            packaged(&warm.stdout, "sha256"),
            spans.contains(r#""name":"Packaged","cat":"query""#),
            fs::metadata(&receipt).unwrap().modified().unwrap()
        ),
        (Some(0), first.clone(), false, modified),
        "{spans}"
    );
    for file in [
        "subrosa.toml",
        "build.rs",
        "src/lib.rs",
        "src/main.rs",
        "tests/main.rs",
        "README.md",
        "data/table.txt",
    ] {
        let path = scratch.0.join("app").join(file);
        let text = fs::read(&path).unwrap();
        fs::write(&path, text).unwrap();
    }
    assert_eq!(sha256(), first);
    fs::remove_dir_all(scratch.0.join("store")).unwrap();
    assert_eq!(sha256(), first);
    let archive = fs::read(scratch.0.join("target/package/app-0.1.0.crate")).unwrap();
    assert_eq!(subrosa::digest::Sha256::of(&archive).hex().digits(64), first);
}

/// Contract: an archive holds `Cargo.toml`, `Cargo.lock` for a package with a binary, the
/// top entry of the root file of each crate, the top entry of each file that the check read, the readme, and the license
/// file. It leaves out each hidden path, each member below the package, and each path that `exclude` takes. A license file outside the package goes to the top of
/// the archive, and a file of the package with its name is SR4012. `--list` writes no archive, also no blob in the
/// store. A read below the root and outside the package is SR4012, which names the file and the action, and the command
/// exits 1.
/// On Unix, a link counts as the file that it names, below the root of the workspace: a link to a file of the package
/// or of the root keeps its own path, and a link to a file outside the root, or to a hidden file of the root, is
/// SR4012, which names the link and its target, and no archive comes. Each license text at the top of the package goes
/// in, and a directory that holds the manifest of another package stays out, as `cargo package --list` gives them
/// (task 07, defect 18). Catches no `read` rule, hidden entries kept, a member below the package kept, a license text
/// left out (semver, serde_json, and thiserror lost `LICENSE-APACHE` and `LICENSE-MIT`), a package below it that is no
/// member kept (serde_json `tests/crate/Cargo.toml`), `exclude` ignored, a pattern of one name taken only at the top,
/// a license file outside the package left out, a blob of `--list`, a read outside the package that passes,
/// and an archive that holds the bytes of a file outside the root, or of a hidden file of the root (`.env`), through a
/// link. The warm list retains each reason, including license and generated files. The Clippy configuration
/// of the root controls the check but is no input of the archive. Oracle: `cargo package --list` of semver and
/// serde_json for the license texts and the package below, and the rules of packaging, by hand from the fixture: the
/// build script reads `data/table.txt`, so `data/other.txt` goes in beside it, `exclude` takes `tests/big` and
/// `src/old.bak` (`*.bak`, a pattern of one name), and no rule selects `docs/notes.md`, `assets/`, or
/// `.github/ci.yml`. The real path of the target of the link comes from the standard library.
#[test]
fn a_package_holds_what_its_crates_and_build_read() {
    let scratch = Scratch::new("package-select");
    publishable(&scratch, "\"app\", \"app/data/plugin\"");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &(root + "\n[lints.clippy]\n"));
    scratch.write("clippy.toml", "");
    scratch.write("app/docs/notes.md", "notes\n");
    scratch.write("app/.github/ci.yml", "on: push\n");
    scratch.write("app/data/.notes", "hidden\n");
    scratch.write("app/data/plugin/subrosa.toml", "[package]\nname = \"plugin\"\n");
    scratch.write("app/data/plugin/src/lib.rs", "");
    scratch.write("notes.txt", "the notes of the workspace\n");
    let manifest = fs::read_to_string(scratch.0.join("app/subrosa.toml")).unwrap();
    let selection = "license-file = \"../LICENSE\"\nexclude = [\"tests/big\", \"*.bak\"]\n";
    scratch.write("app/subrosa.toml", &(manifest + selection));
    scratch.write("LICENSE", "MIT\n");
    scratch.write("app/assets/logo.png", "png\n");
    scratch.write("app/assets/readme.txt", "assets\n");
    scratch.write("app/tests/big/data.bin", "big\n");
    scratch.write("app/src/old.bak", "old\n");
    // License texts at the top of the package, and two packages that are no members below directories that a rule
    // selects: one of Cargo, as serde_json 1.0.151 holds one in `tests/crate/`, and one native.
    scratch.write("app/LICENSE-MIT", "MIT\n");
    scratch.write("app/COPYING.md", "copying\n");
    scratch.write("app/tests/crate/Cargo.toml", "[package]\nname = \"crate\"\n");
    scratch.write("app/tests/crate/test.rs", "");
    scratch.write("app/data/nested/subrosa.toml", "[package]\nname = \"nested\"\n");
    scratch.write("app/data/nested/src/lib.rs", "");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("table.txt", scratch.0.join("app/data/alias.txt")).unwrap();
        std::os::unix::fs::symlink(scratch.0.join("notes.txt"), scratch.0.join("app/data/notes.txt")).unwrap();
    }
    let listed = scratch.sr(&["package", "--list", "--format", "json"]);
    assert_eq!(listed.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&listed.stdout);
    let files: Vec<&str> = stdout
        .lines()
        .filter(|line| line.starts_with(r#"{"type":"file","#))
        .collect();
    let file = |path: &str, reason: &str| {
        let source = match reason {
            "generated" => "null".to_owned(),
            _ => format!("\"app/{path}\""),
        };
        format!(r#"{{"type":"file","package":"app","path":"{path}","source":{source},"reason":"{reason}"}}"#)
    };
    let license =
        r#"{"type":"file","package":"app","path":"LICENSE","source":"LICENSE","reason":"license"}"#.to_owned();
    let expected = [
        file("COPYING.md", "license"),
        file("Cargo.lock", "generated"),
        file("Cargo.toml", "generated"),
        license,
        file("LICENSE-MIT", "license"),
        file("README.md", "readme"),
        file("build.rs", "crate"),
        #[cfg(unix)]
        file("data/alias.txt", "read"),
        #[cfg(unix)]
        file("data/notes.txt", "read"),
        file("data/other.txt", "read"),
        file("data/table.txt", "read"),
        file("src/lib.rs", "crate"),
        file("src/main.rs", "crate"),
        file("tests/main.rs", "crate"),
    ];
    assert_eq!(files, expected);
    let warm = scratch.sr(&["package", "--list", "--format", "json"]);
    let stdout = String::from_utf8_lossy(&warm.stdout);
    let files: Vec<String> = stdout
        .lines()
        .filter(|line| line.starts_with(r#"{"type":"file","#))
        .map(ToString::to_string)
        .collect();
    assert_eq!((warm.status.code(), files), (Some(0), expected.to_vec()));
    // `--list` writes no archive: no file in `target/package/`, and no blob in the store.
    let blobs: Vec<_> = (fs::read_dir(scratch.0.join("store/blobs-v1"))
        .into_iter()
        .flatten()
        .flatten())
    .map(|entry| entry.file_name())
    .collect();
    assert_eq!((scratch.0.join("target/package").exists(), blobs), (false, Vec::new()));
    // A file of the package with the name of the license file.
    scratch.write("app/LICENSE", "MIT\n");
    let twice = scratch.sr(&["package", "--list"]);
    let error = "error[SR4012]: the archive of `app` cannot hold `LICENSE`: it is a file of the package, and its license \
                 `LICENSE` takes that name\n";
    let stderr = String::from_utf8_lossy(&twice.stderr).replace("\r\n", "\n");
    assert_eq!(
        (twice.status.code(), stderr.contains(error)),
        (Some(1), true),
        "{stderr}"
    );
    fs::remove_file(scratch.0.join("app/LICENSE")).unwrap();
    #[cfg(unix)]
    {
        // A file beside the root of the workspace, outside it.
        let secret = scratch.0.with_extension("secret");
        fs::write(&secret, "secret\n").unwrap();
        std::os::unix::fs::symlink(&secret, scratch.0.join("app/src/secret.rs")).unwrap();
        let linked = scratch.sr(&["package", "-p", "app", "--no-verify"]);
        let stderr = String::from_utf8_lossy(&linked.stderr);
        let target = fs::canonicalize(&secret).unwrap();
        let error = format!(
            "error[SR4012]: `src/secret.rs` of `app` is a link to `{}`, which is outside the root of the workspace\n",
            target.display()
        );
        assert_eq!(
            (
                linked.status.code(),
                stderr.contains(&error),
                scratch.0.join("target/package").exists()
            ),
            (Some(1), true, false),
            "{stderr}"
        );
        fs::remove_file(scratch.0.join("app/src/secret.rs")).unwrap();
        fs::remove_file(&secret).unwrap();
        // A hidden file of the root, such as the secrets of `.env`, is no file of an archive either.
        scratch.write(".env", "TOKEN=secret\n");
        std::os::unix::fs::symlink(scratch.0.join(".env"), scratch.0.join("app/src/env.rs")).unwrap();
        let linked = scratch.sr(&["package", "-p", "app", "--no-verify"]);
        let stderr = String::from_utf8_lossy(&linked.stderr);
        let target = fs::canonicalize(scratch.0.join(".env")).unwrap();
        let error = format!(
            "error[SR4012]: `src/env.rs` of `app` is a link to `{}`, which is a hidden file of the workspace\n",
            target.display()
        );
        assert_eq!(
            (linked.status.code(), stderr.contains(&error)),
            (Some(1), true),
            "{stderr}"
        );
        fs::remove_file(scratch.0.join("app/src/env.rs")).unwrap();
    }
    scratch.write("shared/x.txt", "shared\n");
    scratch.write(
        "app/build.rs",
        &TABLE.replace(
            "fn main() {\n",
            "fn main() {\n    std::fs::read(\"../shared/x.txt\").unwrap();\n    \
             println!(\"cargo::rerun-if-changed=../shared/x.txt\");\n",
        ),
    );
    let outside = scratch.sr(&["package", "-p", "app", "--list"]);
    let stderr = String::from_utf8_lossy(&outside.stderr).replace("\r\n", "\n");
    let error = "error[SR4012]: the run of the build script of `app` read `shared/x.txt`, which is outside the package \
                 `app`\n";
    assert_eq!(
        (outside.status.code(), stderr.contains(error)),
        (Some(1), true),
        "{stderr}"
    );
}

/// Contract: when the check of a package fails, `sr package` ends with SR5003, as `sr check` does. It names each crate
/// with errors, and how a compiler ended that gave no text. Catches a command that ends with code 1 and tells nothing.
/// Oracle: a proc macro that ends the process of its compiler with the code 3.
#[test]
fn a_package_whose_check_fails_tells_why() {
    let scratch = Scratch::new("package-fails");
    publishable(&scratch, "\"app\", \"ends\"");
    scratch.write(
        "ends/subrosa.toml",
        "[package]\nname = \"ends\"\n\n[crates.ends]\nkind = \"proc-macro\"\n",
    );
    scratch.write(
        "ends/src/lib.rs",
        "#[proc_macro]\npub fn ends(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
         std::process::exit(3)\n}\n",
    );
    let manifest = fs::read_to_string(scratch.0.join("app/subrosa.toml")).unwrap();
    scratch.write("app/subrosa.toml", &format!("{manifest}\n[deps]\nends = true\n"));
    scratch.write("app/src/lib.rs", "ends::ends!();\n");
    let output = scratch.sr(&["package", "-p", "app"]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    let error = "error[SR5003]: build failed · 1 crate had errors (app)\n  = note: `app` failed with no error \
                 diagnostic: it exited with code 3\nRun `sr explain SR5003` for the explanation.\n";
    assert_eq!(
        (output.status.code(), stderr.ends_with(error)),
        (Some(1), true),
        "{stderr}"
    );
}

/// Contract: with `include`, an archive holds only the files that its patterns take, the readme, the license file,
/// `Cargo.toml`, and `Cargo.lock`, as `cargo package` packs them. A pattern of one name takes a file at any depth. The
/// published manifest leaves out each crate whose root file the archive does not hold, so the archive builds as a
/// consumer gets it. Catches a crate root, a file beside a read file, or a license text in the archive though `include`
/// leaves it out (rand packed `examples/*.rs` and `tests/*.rs`, task 07, defect 19), a readme left out, and a published
/// test or example with no root file. Cargo gives the listed paths with `!assets/private.png` in its include list.
/// It also lists its generated `Cargo.toml.orig`.
#[test]
fn a_package_with_include_holds_only_what_include_takes() {
    let scratch = Scratch::new("package-include");
    publishable(&scratch, "\"app\"");
    let manifest = fs::read_to_string(scratch.0.join("app/subrosa.toml")).unwrap();
    let include = "include = [\"src\", \"build.rs\", \"data/table.txt\", \"*.png\", \"LICENSE-*\"]\n";
    scratch.write(
        "app/subrosa.toml",
        &(manifest + include + "exclude = [\"assets/private.png\"]\n"),
    );
    scratch.write("app/examples/demo.rs", "fn main() {}\n");
    scratch.write("app/assets/logo.png", "png\n");
    scratch.write("app/assets/private.png", "private\n");
    scratch.write("app/LICENSE-MIT", "MIT\n");
    scratch.write("app/COPYING", "copying\n");
    let listed = scratch.sr(&["package", "--list", "--format", "json"]);
    let stdout = String::from_utf8_lossy(&listed.stdout);
    let files: Vec<String> = (stdout.lines())
        .filter(|line| line.starts_with(r#"{"type":"file","#))
        .map(|line| Json::parse(line).get("path").text().to_owned())
        .collect();
    let cargo = [
        "Cargo.lock",
        "Cargo.toml",
        "LICENSE-MIT",
        "README.md",
        "assets/logo.png",
        "build.rs",
        "data/table.txt",
        "src/lib.rs",
        "src/main.rs",
    ];
    assert_eq!(
        (listed.status.code(), files),
        (Some(0), cargo.map(str::to_owned).to_vec())
    );
    let verified = scratch.sr(&["package", "-p", "app"]);
    assert_eq!(verified.status.code(), Some(0));
}

/// Contract: Cargo builds the archives of `sr package` as a consumer gets them from a
/// registry. `app` depends on the publishable member `util`, which depends on the publishable member `base`, so `sr
/// package -p app` gives three archives. It runs offline, so it reads no index, and each member record of `Cargo.lock`
/// takes the checksum of the archive of the member. A consumer of the pinned Cargo builds `app` offline from a local
/// registry that holds them, and `cargo install --locked` installs `app`, which prints its line. `cargo metadata
/// --locked` of the extracted `app` takes its `Cargo.lock` with no change. On Unix a script with mode 0o755 extracts
/// with mode 0o755. Catches a header checksum that Cargo refuses, the build script left out of the published manifest,
/// a read of an index offline, a member record of another checksum in `Cargo.lock`, which `--locked` refuses, a member
/// record with no checksum, which `install` fills in and `metadata` refuses, and the executable bit dropped. Oracle:
/// the pinned Cargo, and the index line of each archive, written by hand from the registry format with the `sha256` of
/// its `package` record.
#[test]
fn cargo_builds_the_archive_from_a_local_registry() {
    let scratch = Scratch::new("package-cargo");
    publishable(&scratch, "\"base\", \"util\", \"app\"");
    scratch.write(
        "base/subrosa.toml",
        "[package]\nname = \"base\"\nversion = \"0.2.0\"\nlicense = \"MIT\"\ndescription = \"Marks.\"\n\
         publish = [\"crates-io\"]\n",
    );
    scratch.write("base/src/lib.rs", "pub const MARK: &str = \"!\";\n");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\nversion = \"0.3.1\"\nlicense = \"MIT\"\ndescription = \"Helps.\"\n\
         publish = [\"crates-io\"]\n\n[deps]\nbase = true\n",
    );
    scratch.write(
        "util/src/lib.rs",
        "pub fn exclaim(text: &str) -> String {\n    format!(\"{text}{}\", base::MARK)\n}\n",
    );
    let app = fs::read_to_string(scratch.0.join("app/subrosa.toml")).unwrap();
    scratch.write("app/subrosa.toml", &format!("{app}\n[deps]\nutil = true\n"));
    scratch.write(
        "app/src/lib.rs",
        "pub fn table() -> String {\n    util::exclaim(include!(concat!(env!(\"OUT_DIR\"), \"/table.rs\")).trim())\n}\n",
    );
    scratch.write("app/data/run.sh", "#!/bin/sh\necho run\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(scratch.0.join("app/data/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let output = scratch.sr(&["package", "-p", "app", "--offline", "--format", "json"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let sha256 = |name: &str| {
        let record = (stdout.lines())
            .find(|line| line.starts_with(&format!(r#"{{"type":"package","name":"{name}","#)))
            .unwrap();
        packaged(record.as_bytes(), "sha256")
    };
    let registry = scratch.0.join("local");
    for archive in ["app-0.1.0.crate", "util-0.3.1.crate", "base-0.2.0.crate"] {
        fs::create_dir_all(&registry).unwrap();
        fs::copy(scratch.0.join("target/package").join(archive), registry.join(archive)).unwrap();
    }
    scratch.write(
        "local/index/3/a/app",
        &format!(
            "{{\"name\":\"app\",\"vers\":\"0.1.0\",\"deps\":[{{\"name\":\"util\",\"req\":\"^0.3.1\",\"features\":[],\
             \"optional\":false,\"default_features\":true,\"target\":null,\"kind\":\"normal\"}}],\"cksum\":\"{}\",\
             \"features\":{{}},\"yanked\":false}}\n",
            sha256("app")
        ),
    );
    scratch.write(
        "local/index/ut/il/util",
        &format!(
            "{{\"name\":\"util\",\"vers\":\"0.3.1\",\"deps\":[{{\"name\":\"base\",\"req\":\"^0.2.0\",\"features\":[],\
             \"optional\":false,\"default_features\":true,\"target\":null,\"kind\":\"normal\"}}],\"cksum\":\"{}\",\
             \"features\":{{}},\"yanked\":false}}\n",
            sha256("util")
        ),
    );
    scratch.write(
        "local/index/ba/se/base",
        &format!(
            "{{\"name\":\"base\",\"vers\":\"0.2.0\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\"yanked\":false}}\n",
            sha256("base")
        ),
    );
    scratch.write(
        "consumer/Cargo.toml",
        "[package]\nname = \"consumer\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[dependencies]\napp = \"0.1.0\"\n",
    );
    scratch.write(
        "consumer/src/main.rs",
        "fn main() {\n    print!(\"{}\", app::table());\n}\n",
    );
    scratch.write(
        // In the home of Cargo, which `cargo install` reads: it reads no configuration of its working directory.
        "cargo-home/config.toml",
        &format!(
            "[source.crates-io]\nreplace-with = \"local\"\n\n[source.local]\nlocal-registry = '{}'\n",
            registry.display()
        ),
    );
    // The pinned Cargo in the consumer, with a home of its own and the variables of the host that it reads.
    let cargo = |args: &[&str]| {
        let mut cargo = cargo::consumer(&scratch.0.join("consumer"), &scratch.0.join("cargo-home"));
        let output = cargo.args(args).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    cargo(&["build", "--offline"]);
    let consumer = scratch
        .0
        .join("consumer/target/debug")
        .join(format!("consumer{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(Command::new(consumer).output().unwrap().stdout, b"the table!");
    let installed = scratch.0.join("installed");
    cargo(&[
        "install",
        "app",
        "--locked",
        "--offline",
        "--root",
        &installed.display().to_string(),
    ]);
    let app = installed
        .join("bin")
        .join(format!("app{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(Command::new(app).output().unwrap().stdout, b"the table!");
    // Cargo resolves the package as it extracted it to the same `Cargo.lock`: `--locked` takes no change, also no
    // checksum that a record lacks.
    let extracted = (fs::read_dir(scratch.0.join("cargo-home/registry/src"))
        .unwrap()
        .flatten())
    .map(|entry| entry.path().join("app-0.1.0"))
    .find(|path| path.exists())
    .unwrap();
    let manifest = extracted.join("Cargo.toml").display().to_string();
    cargo(&[
        "metadata",
        "--locked",
        "--offline",
        "--format-version",
        "1",
        "--manifest-path",
        &manifest,
    ]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = extracted.join("data/run.sh");
        assert_eq!(fs::metadata(script).unwrap().permissions().mode() & 0o777, 0o755);
    }
}

/// Writes the registry package `dep` 1.0.0 into the fixture registry of `scratch`, and its tree into the store: `base`,
/// and `extra` with its feature `extra`.
fn extra_dep(scratch: &Scratch) {
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    scratch.write(
        "registry/3/d/dep",
        &format!(
            "{{\"name\":\"dep\",\"vers\":\"1.0.0\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{\"extra\":[]}},\
             \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            "7".repeat(64)
        ),
    );
    let tree = format!("store/src-v1/dep-1.0.0-{}", "7".repeat(32));
    scratch.write(
        &format!("{tree}/Cargo.toml"),
        "[package]\nname = \"dep\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[features]\nextra = []\n",
    );
    scratch.write(
        &format!("{tree}/src/lib.rs"),
        "pub fn base() -> &'static str {\n    \"base\"\n}\n\n#[cfg(feature = \"extra\")]\n\
         pub fn extra() -> &'static str {\n    \"extra\"\n}\n",
    );
}

/// Contract: `sr package` builds the archives as a consumer gets them from a
/// registry, in a scratch root of their own. The scratch lock keeps version preferences from the workspace.
/// Features and patches of other workspace members do not apply. `app` calls `dep::extra()`, which only the feature `extra` of `dep` gives, and only the member `other` turns it on: `sr build`
/// passes, and `sr package` gives the error of rustc in `app` as a dependency, then SR4013, and exits 1. With the
/// feature on its own edge, it passes, and a second run compiles nothing. A package that builds through a root
/// `[patch]` alone fails too. Catches the verification in the domain of the workspace, one scratch root for each
/// workspace, whose lock replays the old archive, a staged version reported as delisted, a copied published checksum,
/// and a `[patch]` copied into the scratch root. Also catches a consumer of an edition that the toolchain of the project
/// does not know, which fails each package of a project on Rust 1.84 or older. Oracle: rustc, which takes `dep::extra`
/// only with the feature and the edition 2024 only from 1.85, and the contract of the design.
#[test]
fn the_verification_builds_the_archive_as_each_consumer_does() {
    let scratch = Scratch::new("package-verify");
    fs::remove_file(scratch.0.join("app/src/main.rs")).unwrap();
    extra_dep(&scratch);
    scratch.root(&["app", "other"], "");
    let app = |deps: &str, call: &str| {
        scratch.write(
            "app/subrosa.toml",
            &format!(
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nlicense = \"MIT\"\ndescription = \"Calls dep.\"\n\
                 publish = [\"crates-io\"]\n\n[deps]\n{deps}\n"
            ),
        );
        scratch.write(
            "app/src/lib.rs",
            &format!("pub fn text() -> &'static str {{\n    dep::{call}()\n}}\n"),
        );
    };
    app("dep = \"1\"", "base");
    scratch.write(
        "other/subrosa.toml",
        "[package]\nname = \"other\"\n\n[deps]\ndep = { version = \"1\", features = [\"extra\"] }\n",
    );
    scratch.write("other/src/lib.rs", "pub use dep::extra;\n");
    // The workspace lock prefers a later registry version of the package being staged.
    let other = fs::read_to_string(scratch.0.join("other/subrosa.toml")).unwrap();
    scratch.write(
        "other/subrosa.toml",
        &(other + "\n[test-deps]\napp = { version = \"0.1.1\", registry = \"crates-io\" }\n"),
    );
    scratch.write(
        "registry/3/a/app",
        &format!(
            "{{\"name\":\"app\",\"vers\":\"0.1.1\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            "8".repeat(64)
        ),
    );
    let tree = format!("store/src-v1/app-0.1.1-{}", "8".repeat(32));
    scratch.write(
        &format!("{tree}/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.1\"\nedition = \"2021\"\n",
    );
    scratch.write(&format!("{tree}/src/lib.rs"), "pub const LATER: u8 = 1;\n");
    let index = format!("index={}", scratch.0.join("registry").display());
    let package = || {
        let output = scratch.sr(&["package", "-p", "app", "--set", &index]);
        let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
        (output.status.code(), stderr)
    };
    assert_eq!(package().0, Some(0));
    let mut packaged = fs::read_dir(scratch.0.join("target/package"))
        .unwrap()
        .map(|entry| entry.unwrap().path());
    let consumer = packaged.find(|path| path.is_dir()).unwrap().join("subrosa.toml");
    assert!(fs::read_to_string(consumer).unwrap().contains("\nedition = \"2015\"\n"));
    let archive = scratch.0.join("target/package/app-0.1.0.crate");
    let passed = fs::read(&archive).unwrap();
    // The copied lock also prefers the same version with the checksum of its older published archive.
    let registry = scratch.0.join("registry/3/a/app");
    let listed = fs::read_to_string(&registry).unwrap();
    let checksum = subrosa::digest::Sha256::of(&passed).hex().digits(64).to_owned();
    let published = listed
        .replace("\"vers\":\"0.1.1\"", "\"vers\":\"0.1.0\"")
        .replace(&"8".repeat(64), &checksum);
    fs::write(&registry, listed + &published).unwrap();
    let other = fs::read_to_string(scratch.0.join("other/subrosa.toml")).unwrap();
    scratch.write(
        "other/subrosa.toml",
        &other.replace("version = \"0.1.1\"", "version = \"=0.1.0\""),
    );
    app("dep = \"1\"", "extra");
    assert_eq!(scratch.sr(&["build", "--set", &index]).status.code(), Some(0));
    let (code, stderr) = package();
    let refused = "error[SR4013]: the archive of `app 0.1.0` does not build as a dependency\n";
    assert_eq!(
        (code, stderr.contains("E0425"), stderr.contains(refused)),
        (Some(1), true, true),
        "{stderr}"
    );
    // The file of an archive comes only after a verification that passed.
    assert!(fs::read(&archive).unwrap() == passed);
    app("dep = { version = \"1\", features = [\"extra\"] }", "extra");
    assert_eq!(package().0, Some(0));
    let (code, stderr) = package();
    assert_eq!(
        (
            code,
            stderr.contains("   Verified app 0.1.0 as a dependency · 0 compiled")
        ),
        (Some(0), true),
        "{stderr}"
    );
    // A package that builds in the workspace through a root `[patch]` alone.
    scratch.root(&["app", "other"], "\n[patch]\ndep = { path = \"patched\" }\n");
    scratch.write(
        "patched/Cargo.toml",
        "[package]\nname = \"dep\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
    );
    scratch.write(
        "patched/src/lib.rs",
        "pub fn extra() -> &'static str {\n    \"patched\"\n}\n\npub fn patched() -> &'static str {\n    \"patched\"\n}\n",
    );
    scratch.write(
        "other/subrosa.toml",
        "[package]\nname = \"other\"\n\n[deps]\ndep = \"1\"\n",
    );
    app("dep = \"1\"", "patched");
    assert_eq!(scratch.sr(&["build", "--set", &index]).status.code(), Some(0));
    let (code, stderr) = package();
    assert_eq!((code, stderr.contains(refused)), (Some(1), true), "{stderr}");
}

/// Writes the members `util`, `kit`, `ring`, and `app` into `scratch`, which publish to the registry `local` at `index`:
/// `util` 0.3.1, a library, `kit`, a library for tests, and `app`, the package of [`publishable`], which also publishes
/// to crates.io, depends on `util` as `helper`, and tests with `kit` and `ring`. `ring` depends on `app`.
fn publishing(scratch: &Scratch, index: &str) {
    publishable(scratch, "\"util\", \"app\"");
    scratch.root(
        &["util", "kit", "ring", "app"],
        &format!("\n[registries]\nlocal = {{ index = \"{index}\" }}\n"),
    );
    for (name, deps) in [("kit", ""), ("ring", "\n[deps]\napp = true\n")] {
        scratch.write(
            &format!("{name}/subrosa.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nlicense = \"MIT\"\ndescription = \"Tests.\"\n\
                 publish = [\"local\"]\n{deps}"
            ),
        );
        scratch.write(&format!("{name}/src/lib.rs"), "pub const KIT: u8 = 1;\n");
    }
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\nversion = \"0.3.1\"\nlicense = \"MIT\"\ndescription = \"Helps.\"\n\
         publish = [\"local\"]\n",
    );
    scratch.write(
        "util/src/lib.rs",
        "pub fn exclaim(text: &str) -> String {\n    format!(\"{text}!\")\n}\n",
    );
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nlicense = \"MIT\"\ndescription = \"Prints a table.\"\n\
         publish = [\"crates-io\", \"local\"]\n\n[deps]\nhelper = { package = \"util\" }\n\n\
         [test-deps]\nkit = true\nring = true\n",
    );
    scratch.write(
        "app/src/lib.rs",
        "pub fn table() -> String {\n    helper::exclaim(include!(concat!(env!(\"OUT_DIR\"), \"/table.rs\")).trim())\n}\n",
    );
}

/// The `publish` records of the JSON lines `stdout`: the name, the outcome, the SHA-256, and whether it has `indexed`.
fn publishes(stdout: &[u8]) -> Vec<(String, String, String, bool)> {
    (String::from_utf8_lossy(stdout).lines())
        .filter(|line| line.starts_with(r#"{"type":"publish","#))
        .map(|line| {
            let record = Json::parse(line);
            (
                record.get("name").text().to_owned(),
                record.get("outcome").text().to_owned(),
                record.get("sha256").text().to_owned(),
                record.get("indexed") != &Json::Null,
            )
        })
        .collect()
}

/// Contract: `sr publish -p app --registry local`
/// publishes the members `util` and `kit` that the published form of `app` names first, then `app`, each once, and
/// waits for the index to list each one. The test edge to `ring`, which depends on `app`, goes with SR4014.
/// A `publish` of two registries with no `--registry` is SR4010, with no request. The registry holds each
/// archive with the `sha256` of its `package` record, and the text of the readme of `app` in its metadata, and the pinned
/// Cargo builds a consumer of `app` from the registry over HTTP. Catches the lengths of the frame of the web API
/// big-endian, the name of the package and the rename of an edge swapped, so Cargo resolves no `util`, `util` published
/// after `app`, which the registry refuses, the full registry history in a bounded query key, and the text of another
/// file of the archive as the readme. Oracle: the local
/// origin of the registry, which writes each index line by the rules of crates.io, the `README.md` of the fixture, and
/// the pinned Cargo.
#[test]
fn sr_publish_sends_the_archive_that_cargo_builds() {
    let scratch = Scratch::new("publish-cargo");
    let local = Registry::new(&scratch.0.join("registry"), "the token");
    publishing(&scratch, &local.index);
    // An index history larger than a query key cannot become part of that key.
    let history: String = (0..2048)
        .map(|patch| format!(
            "{{\"name\":\"util\",\"vers\":\"0.0.{patch}\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\"yanked\":false}}\n",
            "0".repeat(64)
        ))
        .collect();
    local.write("util", &history);
    let publish = |args: &[&str]| {
        let mut command = scratch.command(&[&["publish", "-p", "app", "--format", "json"], args].concat());
        let output = command
            .env("CARGO_REGISTRIES_LOCAL_TOKEN", "the token")
            .output()
            .unwrap();
        eprintln!("{}", String::from_utf8_lossy(&output.stderr));
        output
    };
    let open = publish(&[]);
    let stdout = String::from_utf8_lossy(&open.stdout);
    assert_eq!(
        (
            open.status.code(),
            stdout.contains(r#""code":"SR4010""#),
            local.changes()
        ),
        (Some(1), true, 0),
        "{stdout}"
    );
    let output = publish(&["--registry", "local"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let sha256 = |name: &str| {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let record = (stdout.lines())
            .find(|line| line.starts_with(&format!(r#"{{"type":"package","name":"{name}","#)))
            .unwrap();
        Json::parse(record).get("sha256").text().to_owned()
    };
    let wanted = ["util", "kit", "app"].map(|name| (name.to_owned(), "published".to_owned(), sha256(name), true));
    assert_eq!((publishes(&output.stdout), local.changes()), (wanted.to_vec(), 3));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let warning = r#""code":"SR4014","message":"`app` publishes with no test dependency `ring`""#;
    assert_eq!(stdout.matches(warning).count(), 1, "{stdout}");
    for name in ["util", "kit", "app"] {
        let text = local.file(name);
        let version = if name == "util" { "0.3.1" } else { "0.1.0" };
        let line = text
            .lines()
            .map(Json::parse)
            .find(|line| line.get("vers").text() == version)
            .unwrap();
        assert_eq!(line.get("cksum").text(), sha256(name), "{name}");
    }
    // The registry shows the text of the readme of the archive.
    let metadata = local.metadata("app", "0.1.0");
    assert_eq!(
        (metadata.get("readme").text(), metadata.get("readme_file").text()),
        ("# app\n", "README.md")
    );
    scratch.write(
        "consumer/Cargo.toml",
        "[package]\nname = \"consumer\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[dependencies]\n\
         app = { version = \"0.1.0\", registry = \"local\" }\n",
    );
    scratch.write(
        "consumer/src/main.rs",
        "fn main() {\n    print!(\"{}\", app::table());\n}\n",
    );
    scratch.write(
        "cargo-home/config.toml",
        &format!("[registries.local]\nindex = \"sparse+{}/\"\n", local.index),
    );
    let built = cargo::consumer(&scratch.0.join("consumer"), &scratch.0.join("cargo-home"))
        .arg("run")
        .output()
        .unwrap();
    assert_eq!(
        (built.status.code(), String::from_utf8_lossy(&built.stdout).into_owned()),
        (Some(0), "the table!".to_owned()),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
}

/// Contract: a publish goes out once and proves an uncertain end from the
/// index. A registry that writes the line and drops the connection before its answer gives `published` with one `PUT`.
/// A registry that drops the connection before it writes the line gives SR7011 and exit 1 once `publish-wait` ends,
/// then a second `sr publish` sends once and gives `published`, and a third gives `present` with no `PUT`. A refused
/// token is SR7010 with the detail of the registry, and the index lists nothing. Catches a second send of a body, an
/// uncertain end with no read of the index, and a refusal read as an uncertain end. Oracle: the count of the `PUT`s of
/// the local origin of the registry, and its index.
#[test]
fn a_publish_with_an_unknown_end_never_sends_twice() {
    let scratch = Scratch::new("publish-once");
    let local = Registry::new(&scratch.0.join("registry"), "the token");
    publishing(&scratch, &local.index);
    let publish = |token: &str| {
        let output = scratch.sr(&[
            "publish",
            "-p",
            "util",
            "--token",
            token,
            "--set",
            "publish-wait=1s",
            "--format",
            "json",
        ]);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let codes: Vec<String> = (stdout.lines())
            .filter(|line| line.starts_with(r#"{"type":"diagnostic","#))
            .map(|line| Json::parse(line).get("code").text().to_owned())
            .collect();
        let outcomes: Vec<String> = publishes(&output.stdout).into_iter().map(|record| record.1).collect();
        (output.status.code(), codes, outcomes, local.changes(), stdout)
    };
    let (code, codes, outcomes, puts, stdout) = publish("another token");
    assert_eq!(
        (code, codes, outcomes, puts),
        (Some(1), vec!["SR7010".to_owned()], vec![], 1)
    );
    assert!(stdout.contains("the token is not valid"), "{stdout}");
    assert_eq!(local.file("util"), "");
    local.fault(Fault::DropAfter);
    let (code, codes, outcomes, puts, _) = publish("the token");
    assert_eq!(
        (code, codes, outcomes, puts),
        (Some(0), vec![], vec!["published".to_owned()], 2)
    );
    let util = fs::read_to_string(scratch.0.join("util/subrosa.toml")).unwrap();
    scratch.write("util/subrosa.toml", &util.replace("0.3.1", "0.3.2"));
    local.fault(Fault::DropBefore);
    let (code, codes, outcomes, puts, _) = publish("the token");
    assert_eq!(
        (code, codes, outcomes, puts),
        (Some(1), vec!["SR7011".to_owned()], vec!["unknown".to_owned()], 3)
    );
    let (code, codes, outcomes, puts, _) = publish("the token");
    assert_eq!(
        (code, codes, outcomes, puts),
        (Some(0), vec![], vec!["published".to_owned()], 4)
    );
    let (code, codes, outcomes, puts, _) = publish("the token");
    assert_eq!(
        (code, codes, outcomes, puts),
        (Some(0), vec![], vec!["present".to_owned()], 4)
    );
    assert_eq!(local.file("util").lines().count(), 2);
}

/// Contract: with no variable and no provider, a publish in GitHub Actions takes a token of
/// trusted publishing: the OIDC token of the workflow for the audience of the host of the API, which the registry
/// exchanges for a token of a short life. The publish sends that token, and the command revokes it at its end. Outside
/// GitHub Actions the publish is SR7005, with no request to the registry. Catches the scheme in the audience, the token
/// of the workflow sent to the registry in place of the token of the exchange, and no revoke. Oracle: the trusted
/// publishing of crates.io (`rust-lang/crates-io-auth-action`): the audience, the endpoint, and the revoke, by hand.
#[test]
fn a_publish_in_github_actions_takes_a_token_of_trusted_publishing() {
    let scratch = Scratch::new("publish-trusted");
    let local = Registry::new(&scratch.0.join("registry"), "the token");
    publishing(&scratch, &local.index);
    let audience = local.api.trim_start_matches("http://").to_owned();
    let (github, _) = origin::origin(move |asked| {
        let wanted = format!("/idtoken?api-version=2.0&audience={audience}");
        match (asked.path == wanted, asked.authorization.as_deref()) {
            (true, Some("Bearer the request token")) => (
                200,
                Vec::new(),
                format!(r#"{{"value":"{}"}}"#, registry::JWT).into_bytes(),
            ),
            _ => (403, Vec::new(), Vec::new()),
        }
    });
    let outside = scratch.sr(&["publish", "-p", "util"]);
    let stderr = String::from_utf8_lossy(&outside.stderr);
    assert_eq!(
        (outside.status.code(), stderr.contains("error[SR7005]"), local.changes()),
        (Some(1), true, 0),
        "{stderr}"
    );
    let mut command = scratch.command(&["publish", "-p", "util", "--format", "json"]);
    command.env(
        "ACTIONS_ID_TOKEN_REQUEST_URL",
        format!("{github}/idtoken?api-version=2.0"),
    );
    command.env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "the request token");
    let published = command.output().unwrap();
    let outcomes: Vec<String> = publishes(&published.stdout)
        .into_iter()
        .map(|record| record.1)
        .collect();
    assert_eq!(
        (published.status.code(), outcomes, local.changes(), local.trusted()),
        (Some(0), vec!["published".to_owned()], 1, (1, 1)),
        "{}",
        String::from_utf8_lossy(&published.stdout)
    );
}

/// Contract: `sr yank util@0.3.1` gives the index line of the version `yanked` true, then `--undo`
/// gives it false, each with its `yank` record once the index shows it. A second yank sends nothing. A version that the
/// index does not list is SR7014 with no request. Catches `--undo` sent as a yank, a record with no wait for the index,
/// and a yank of a yanked version sent again. Oracle: the index of the local origin of the registry and the count of
/// its requests.
#[test]
fn sr_yank_and_its_undo_reach_the_index() {
    let scratch = Scratch::new("yank");
    let local = Registry::new(&scratch.0.join("registry"), "the token");
    publishing(&scratch, &local.index);
    assert_eq!(
        scratch
            .sr(&["publish", "-p", "util", "--token", "the token"])
            .status
            .code(),
        Some(0)
    );
    let yank = |args: &[&str]| {
        let wait = ["--set", "publish-wait=2s"];
        let output = scratch.sr(&[&["yank", "--token", "the token", "--format", "json"], &wait[..], args].concat());
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let record = (stdout.lines())
            .find(|line| line.starts_with(r#"{"type":"yank","#))
            .map(Json::parse);
        let yanked = Json::parse(local.file("util").trim_end()).get("yanked") == &Json::Bool(true);
        let state = record.map(|record| {
            let indexed = match record.get("indexed") {
                Json::Number(micros) => Some(*micros),
                _ => None,
            };
            (record.get("yanked") == &Json::Bool(true), indexed)
        });
        (output.status.code(), state, yanked, local.changes(), stdout)
    };
    let (code, state, yanked, changes, stdout) = yank(&["util@0.3.1"]);
    // A wait for the index takes one request at least, so its time is more than zero.
    assert_eq!((code, yanked, changes), (Some(0), true, 2), "{stdout}");
    assert!(matches!(state, Some((true, Some(1..)))), "{stdout}");
    let (code, state, yanked, changes, _) = yank(&["util@0.3.1"]);
    assert_eq!(
        (code, state, yanked, changes),
        (Some(0), Some((true, Some(0))), true, 2)
    );
    let (code, state, yanked, changes, stdout) = yank(&["util@0.3.1", "--undo"]);
    assert_eq!((code, yanked, changes), (Some(0), false, 3), "{stdout}");
    assert!(matches!(state, Some((false, Some(1..)))), "{stdout}");
    let (code, _, _, changes, stdout) = yank(&["util@0.9.0"]);
    assert_eq!(
        (code, stdout.contains(r#""code":"SR7014""#), changes),
        (Some(1), true, 3),
        "{stdout}"
    );
}

/// The publish wait includes the time of an index request after a successful yank.
/// Catches a command that waits for a stalled index past the configured budget.
/// Oracle: the registry accepts the yank and holds the index reply beyond the one-second budget. `sr` reports SR7012.
#[test]
fn a_slow_index_read_cannot_extend_the_publish_wait() {
    use std::{
        sync::{
            Arc, Mutex, OnceLock,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        time::Duration,
    };

    let scratch = Scratch::new("publish-wait");
    let url = Arc::new(OnceLock::<String>::new());
    let base = Arc::clone(&url);
    let (started, requests) = mpsc::channel();
    let (release, held) = mpsc::channel::<()>();
    let held = Mutex::new(held);
    let yanked = AtomicBool::new(false);
    let (server, _) = origin::origin(move |asked| {
        let answer = |body: String| (200, Vec::new(), body.into_bytes());
        match (asked.method.as_str(), asked.path.as_str()) {
            ("GET", "/index/config.json") => {
                let base = base.get().unwrap();
                answer(format!(r#"{{"dl":"{base}/dl","api":"{base}"}}"#))
            }
            ("DELETE", "/api/v1/crates/util/0.3.1/yank") => {
                yanked.store(true, Ordering::Release);
                answer(r#"{"ok":true}"#.to_owned())
            }
            ("GET", "/index/ut/il/util") => {
                let yanked = yanked.load(Ordering::Acquire);
                if yanked {
                    started.send(()).unwrap();
                    // A deadline also releases the fixture if the client waits for this reply.
                    assert_ne!(
                        held.lock().unwrap().recv_timeout(Duration::from_secs(8)),
                        Err(mpsc::RecvTimeoutError::Disconnected)
                    );
                }
                answer(format!(
                    "{{\"name\":\"util\",\"vers\":\"0.3.1\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\"yanked\":{yanked}}}\n",
                    "0".repeat(64)
                ))
            }
            _ => (404, Vec::new(), Vec::new()),
        }
    });
    url.set(server.clone()).unwrap();
    publishing(&scratch, &format!("{server}/index"));
    let output = scratch.sr(&["yank", "util@0.3.1", "--token", "the token", "--set", "publish-wait=1s"]);
    assert_eq!(requests.try_recv(), Ok(()));
    release.send(()).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("warning[SR7012]"), "{stderr}");
}

/// Contract: a version
/// that the registry lists with other bytes is SR7009 before any send: a version number holds one archive forever. The
/// `Cargo.lock` of `app`, which depends on `util`, holds the checksum that the index lists for `util 0.3.1`, because a
/// consumer downloads that archive. Catches a send with no read of the index first, and a member record with the
/// checksum of the staged archive, which Cargo refuses for the archive of the registry. Oracle: the count of the `PUT`s
/// of the local origin of the registry, and its index file of `util`.
#[test]
fn a_listed_version_keeps_the_bytes_of_the_registry() {
    let scratch = Scratch::new("publish-other");
    let local = Registry::new(&scratch.0.join("registry"), "the token");
    publishing(&scratch, &local.index);
    let line = format!(
        r#"{{"name":"util","vers":"0.3.1","deps":[],"cksum":"{}","features":{{}},"yanked":false}}"#,
        "5".repeat(64)
    );
    local.write("util", &format!("{line}\n"));
    let output = scratch.sr(&["publish", "-p", "util", "--token", "the token"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        (
            output.status.code(),
            stderr.contains("error[SR7009]: the registry `local` holds `util 0.3.1` with other bytes"),
            local.changes()
        ),
        (Some(1), true, 0),
        "{stderr}"
    );
    let packaged = scratch.sr(&["package", "-p", "app", "--registry", "local"]);
    assert_eq!(packaged.status.code(), Some(0));
    let lock = archived(&scratch.0.join("target/package/app-0.1.0.crate"), "Cargo.lock");
    let util = (lock.split("[[package]]"))
        .find(|record| record.contains("\nname = \"util\"\n"))
        .unwrap();
    let checksum = (util.lines())
        .find_map(|line| line.strip_prefix("checksum = \"")?.strip_suffix('"'))
        .unwrap();
    let listed = Json::parse(local.file("util").trim_end());
    assert_eq!(checksum, listed.get("cksum").text(), "{lock}");
}
