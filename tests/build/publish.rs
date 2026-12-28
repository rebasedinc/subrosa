//! Packaging, verification, publication, and yanks.

use super::Scratch;
use super::TABLE;
use super::age;
use super::archived;
use super::cargo;
use super::coded;
use super::git;
use super::json::Json;
use super::origin;
use super::packaged;
use super::publishable;
use super::records;
use super::registry;
use super::registry::Fault;
use super::registry::Registry;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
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

/// Contract: with no Git repository and no `include`, an archive holds each file below the directory of its package, with
/// `Cargo.toml`, `Cargo.lock` for a package with a binary, and the license file. It leaves out each hidden path, each
/// directory of another package, and each path that `exclude` takes. One warning says that no commit names the archive. A
/// license file outside the package goes to the top of the archive, and a file of the package with its name is SR4012.
/// `--list` writes no archive, also no blob in the store. A read below the root and outside the package is SR4012, which
/// names the file and the action, and the command exits 1.
/// On Unix, a link counts as the file that it names, below the root of the workspace: a link to a file of the package
/// or of the root keeps its own path, and a link to a file outside the root, or to a hidden file of the root, is
/// SR4012, which names the link and its target, and no archive comes. Catches a file that no crate and no build reads left
/// out (`docs/notes.md`), hidden entries kept, a member below the package kept, a package below it that is no member kept
/// (serde_json `tests/crate/Cargo.toml`), `exclude` ignored, a pattern of one name taken only at the top, a license file
/// outside the package left out, a blob of `--list`, a read outside the package that passes, and an archive that holds
/// the bytes of a file outside the root, or of a hidden file of the root (`.env`), through a link. The warm list retains
/// each reason. The Clippy configuration of the root controls the check but is no input of the archive. Oracle: the rules
/// of packaging, by hand from the fixture. The real path of the target of the link comes from the standard library.
#[test]
fn a_package_holds_each_file_of_its_directory_but_the_hidden_ones() {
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
    scratch.write("app/tests/big/data.bin", "big\n");
    scratch.write("app/src/old.bak", "old\n");
    scratch.write("app/LICENSE-MIT", "MIT\n");
    // Two packages that are no members: one of Cargo, as serde_json 1.0.151 holds one in `tests/crate/`, and one native.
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
        file("Cargo.lock", "generated"),
        file("Cargo.toml", "generated"),
        license,
        file("LICENSE-MIT", "default"),
        file("README.md", "readme"),
        file("assets/logo.png", "default"),
        file("build.rs", "default"),
        #[cfg(unix)]
        file("data/alias.txt", "default"),
        #[cfg(unix)]
        file("data/notes.txt", "default"),
        file("data/other.txt", "default"),
        file("data/table.txt", "default"),
        file("docs/notes.md", "default"),
        file("src/lib.rs", "default"),
        file("src/main.rs", "default"),
        file("tests/main.rs", "default"),
    ];
    assert_eq!(files, expected);
    let unnamed = r#""code":"SR4035","message":"no commit names the archive of `app`""#;
    assert_eq!(stdout.matches(unnamed).count(), 1, "{stdout}");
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
/// `Cargo.toml`, and `Cargo.lock`, as `cargo package` packs them. A pattern of one name takes a file at any depth, and a
/// pattern can name a hidden file. `exclude` wins over `include`, also for a file of a directory that `include` names.
/// The published manifest leaves out each crate whose root file the archive does not hold, so the archive builds as a
/// consumer gets it. Catches a hidden file that `include` names left out, so its reader fails to compile at each
/// consumer, a hidden file that it does not name kept, a crate root, a file beside a read file, or a license text in the
/// archive though `include` leaves it out (rand packed `examples/*.rs` and `tests/*.rs`, task 07, defect 19), a readme
/// left out, and a published test or example with no root file. Cargo gives the listed paths with
/// `!assets/private.png` in its include list. It also lists its generated `Cargo.toml.orig`.
#[test]
fn a_package_with_include_holds_only_what_include_takes() {
    let scratch = Scratch::new("package-include");
    publishable(&scratch, "\"app\"");
    let manifest = fs::read_to_string(scratch.0.join("app/subrosa.toml")).unwrap();
    let include = "include = [\"src\", \"build.rs\", \"/data/table.txt\", \"*.png\", \"LICENSE-*\", \"/.config/*.json\", \
                   \"assets\"]\n";
    scratch.write(
        "app/subrosa.toml",
        &(manifest + include + "exclude = [\"assets/private.png\"]\n"),
    );
    scratch.write("app/examples/demo.rs", "fn main() {}\n");
    scratch.write("app/assets/logo.png", "png\n");
    scratch.write("app/assets/private.png", "private\n");
    scratch.write("app/LICENSE-MIT", "MIT\n");
    scratch.write("app/COPYING", "copying\n");
    scratch.write("app/.config/data.json", "{}");
    scratch.write("app/.config/secret.toml", "");
    let library = fs::read_to_string(scratch.0.join("app/src/lib.rs")).unwrap();
    let hidden = "pub const HIDDEN: &str = include_str!(\"../.config/data.json\");\n";
    scratch.write("app/src/lib.rs", &(library + hidden));
    let listed = scratch.sr(&["package", "--list", "--format", "json"]);
    let stdout = String::from_utf8_lossy(&listed.stdout);
    let files: Vec<String> = (stdout.lines())
        .filter(|line| line.starts_with(r#"{"type":"file","#))
        .map(|line| Json::parse(line).get("path").text().to_owned())
        .collect();
    let cargo = [
        ".config/data.json",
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

/// Contract: `sr package --list` gives the files of a package whose dependency no registry holds, and SR4011 warns of it.
/// The archive itself stops with that error. Catches a list that stops, so nobody can see the files before the dependency
/// has a release. Oracle: `cargo package --list` on such a package, which gives its files, and the fixture by hand.
#[test]
fn a_list_gives_the_files_of_a_package_that_no_registry_takes_yet() {
    let scratch = Scratch::new("package-refused");
    publishable(&scratch, "\"app\", \"dep\"");
    let manifest = fs::read_to_string(scratch.0.join("app/subrosa.toml")).unwrap();
    scratch.write("app/subrosa.toml", &(manifest + "\n[deps]\ndep = true\n"));
    scratch.write("dep/subrosa.toml", "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n");
    scratch.write("dep/src/lib.rs", "");
    let refusal = "SR4011 `app` cannot publish its dependency `dep`: the member `dep` does not publish to `crates-io`";
    for (args, code, files) in [
        (
            &["package", "-p", "app", "--list", "--format", "json"][..],
            0,
            &[
                "Cargo.lock",
                "Cargo.toml",
                "README.md",
                "build.rs",
                "data/other.txt",
                "data/table.txt",
                "src/lib.rs",
                "src/main.rs",
                "tests/main.rs",
            ][..],
        ),
        (&["package", "-p", "app", "--allow-dirty", "--format", "json"], 1, &[]),
    ] {
        let output = scratch.sr(args);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let listed: Vec<String> = (records(&stdout, "file").into_iter())
            .map(|record| Json::parse(record).get("path").text().to_owned())
            .collect();
        let mut told = coded(&output.stdout);
        // No repository holds the fixture.
        told.retain(|line| !line.starts_with("SR4035 "));
        assert_eq!(
            (output.status.code(), listed, told),
            (
                Some(code),
                files.iter().map(|&file| file.to_owned()).collect(),
                vec![refusal.to_owned()]
            ),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// The paths that `sr package --list` gives for the package `package`, with `args`.
fn listing(scratch: &Scratch, package: &str, args: &[&str]) -> Vec<String> {
    let listed = scratch.sr(&[&["package", "--list", "--format", "json", "-p", package], args].concat());
    let stdout = String::from_utf8_lossy(&listed.stdout);
    assert_eq!(listed.status.code(), Some(0), "{stdout}");
    (stdout.lines())
        .filter(|line| line.starts_with(r#"{"type":"file","#))
        .map(|line| Json::parse(line).get("path").text().to_owned())
        .collect()
}

/// The paths that `cargo package --list` of the pinned Cargo gives for `package` in the checkout at `root`. Cargo adds its
/// own `Cargo.toml.orig`, and it packs a `Cargo.lock` with each library, which `sr` packs with a program alone.
pub(super) fn listing_of_cargo(root: &Path, package: &str) -> Vec<String> {
    let listed = cargo::consumer(root, &root.join("cargo-home"))
        .args(["package", "--list", "--offline", "--allow-dirty", "-p", package])
        .output()
        .unwrap();
    assert!(listed.status.success(), "{}", String::from_utf8_lossy(&listed.stderr));
    let mut paths: Vec<String> = (String::from_utf8_lossy(&listed.stdout).lines())
        .map(|line| line.replace('\\', "/"))
        .filter(|path| path != "Cargo.toml.orig")
        .collect();
    paths.sort_unstable();
    paths
}

/// Contract: in a Git repository an archive holds the files of the commit. A file that Git ignores stays out, and a
/// hidden file too, and `.cargo_vcs_info.json` names the commit. An untracked file or a change of a tracked one stops
/// `sr package` and `sr publish` with SR4035, which names each file, and no archive comes. `--list` always works.
/// `--allow-dirty` permits each file and prints it, and the commit file then says so. An ignored file enters only when
/// `include` names it, and it differs from the commit, so it needs `--allow-dirty`. The files of a commit of an outer
/// repository and those of a repository below the package count too. Catches the key of a developer that `.gitignore`
/// names in a published archive, an uncommitted edit that reaches crates.io, and a commit file that Cargo writes
/// in another form. Oracle: `cargo package --list` of the pinned Cargo in the export of the same checkout, and the bytes of
/// `.cargo_vcs_info.json` in the archive of `cargo package`, both for a clean and for a changed tree.
#[test]
fn a_package_holds_the_files_of_its_commit() {
    let scratch = Scratch::new("package-commit");
    publishable(&scratch, "\"app\"");
    scratch.write(".gitignore", "/store/\n/target/\n/cargo-home/\n*.key\n");
    scratch.write("app/.gitignore", "/data/local.txt\n");
    scratch.write("app/deploy.key", "secret\n");
    scratch.write("app/data/local.txt", "local\n");
    scratch.write("app/docs/notes.md", "notes\n");
    assert_eq!(scratch.sr(&["export"]).status.code(), Some(0));
    git::run(&scratch.0, &["init", "--quiet"]);
    git::run(&scratch.0, &["add", "."]);
    git::run(&scratch.0, &["commit", "--quiet", "-m", "one"]);
    let clean = listing(&scratch, "app", &[]);
    let expected = [
        ".cargo_vcs_info.json",
        "Cargo.lock",
        "Cargo.toml",
        "README.md",
        "build.rs",
        "data/other.txt",
        "data/table.txt",
        "docs/notes.md",
        "src/lib.rs",
        "src/main.rs",
        "tests/main.rs",
    ];
    assert_eq!(clean, expected);
    assert_eq!(clean, listing_of_cargo(&scratch.0, "app"));
    let archive = scratch.0.join("target/package/app-0.1.0.crate");
    let commit_file = |cargo: bool| {
        if archive.exists() {
            fs::remove_file(&archive).unwrap();
        }
        let output = match cargo {
            true => cargo::consumer(&scratch.0, &scratch.0.join("cargo-home"))
                .args(["package", "--no-verify", "--offline", "--allow-dirty", "-p", "app"])
                .output()
                .unwrap(),
            false => scratch.sr(&["package", "--no-verify", "--allow-dirty", "-p", "app"]),
        };
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{stderr}");
        (archived(&archive, ".cargo_vcs_info.json"), stderr)
    };
    let (named, said) = commit_file(false);
    let head = git::run(&scratch.0, &["rev-parse", "HEAD"]);
    assert_eq!(
        (named.contains(&head), said.contains("SR4035")),
        (true, false),
        "{named}{said}"
    );
    assert_eq!(named, commit_file(true).0);
    // A new file, and an edit of a tracked one.
    fs::remove_file(&archive).unwrap();
    scratch.write("app/data/new.txt", "new\n");
    let readme = "# app\n\nA draft.\n";
    scratch.write("app/README.md", readme);
    let differs = "error[SR4035]: the archive of `app` takes 2 files that differ from the commit\n  = note: \
                   `app/README.md`\n  = note: `app/data/new.txt`\n";
    for args in [
        &["package", "-p", "app"][..],
        &["publish", "-p", "app", "--token", "none"],
    ] {
        let stopped = scratch.sr(args);
        let stderr = String::from_utf8_lossy(&stopped.stderr).replace("\r\n", "\n");
        assert_eq!(
            (stopped.status.code(), stderr.contains(differs), archive.exists()),
            (Some(1), true, false),
            "{stderr}"
        );
    }
    let changed = listing(&scratch, "app", &[]);
    assert!(changed.contains(&"data/new.txt".to_owned()));
    assert_eq!(changed, listing_of_cargo(&scratch.0, "app"));
    let (dirty, said) = commit_file(false);
    let printed = differs.replace("error", "warning");
    assert!(said.replace("\r\n", "\n").contains(&printed), "{said}");
    assert_eq!(dirty, commit_file(true).0);
    assert!(dirty.contains("\"dirty\": true"), "{dirty}");
    // An ignored file enters only through `include`.
    git::run(&scratch.0, &["checkout", "--quiet", "--", "."]);
    fs::remove_file(scratch.0.join("app/data/new.txt")).unwrap();
    let manifest = fs::read_to_string(scratch.0.join("app/subrosa.toml")).unwrap();
    scratch.write(
        "app/subrosa.toml",
        &(manifest + "include = [\"/src\", \"/build.rs\", \"/data/*.txt\"]\n"),
    );
    assert_eq!(scratch.sr(&["export"]).status.code(), Some(0));
    git::run(&scratch.0, &["add", "."]);
    git::run(&scratch.0, &["commit", "--quiet", "-m", "two"]);
    let named = listing(&scratch, "app", &[]);
    assert_eq!(
        (named.contains(&"data/local.txt".to_owned()), &named),
        (true, &listing_of_cargo(&scratch.0, "app"))
    );
    let stopped = scratch.sr(&["package", "-p", "app"]);
    let stderr = String::from_utf8_lossy(&stopped.stderr).replace("\r\n", "\n");
    let ignored = "error[SR4035]: the archive of `app` takes a file that differs from the commit\n  = note: \
                   `app/data/local.txt`, which Git ignores\n";
    assert_eq!(
        (stopped.status.code(), stderr.contains(ignored)),
        (Some(1), true),
        "{stderr}"
    );
    // A repository below the package, such as a submodule: its commit holds its files.
    scratch.write(
        "app/subrosa.toml",
        &fs::read_to_string(scratch.0.join("app/subrosa.toml")).unwrap().replace(
            "\"/data/*.txt\"",
            "\"/data/table.txt\", \"/data/other.txt\", \"/vendor\"",
        ),
    );
    scratch.write("app/vendor/kept.txt", "kept\n");
    scratch.write("app/vendor/new.txt", "new\n");
    let vendor = scratch.0.join("app/vendor");
    git::run(&vendor, &["init", "--quiet"]);
    git::run(&vendor, &["add", "kept.txt"]);
    git::run(&vendor, &["commit", "--quiet", "-m", "vendor"]);
    git::run(&scratch.0, &["add", "."]);
    git::run(&scratch.0, &["commit", "--quiet", "-m", "three"]);
    let stopped = scratch.sr(&["package", "-p", "app"]);
    let stderr = String::from_utf8_lossy(&stopped.stderr).replace("\r\n", "\n");
    let nested = "takes a file that differs from the commit\n  = note: `app/vendor/new.txt`\n";
    assert_eq!(
        (stopped.status.code(), stderr.contains(nested)),
        (Some(1), true),
        "{stderr}"
    );
}

/// Contract: a package with a fuzz crate in a directory below it packs, and that directory stays out. The fuzz package is a
/// domain of its own that names the package by its path. Catches a package that the path of its fuzz domain makes
/// another package, so each of its files is SR4012. Oracle: `cargo package --list` in the export.
#[test]
fn a_package_with_a_fuzz_domain_packs() {
    let scratch = Scratch::new("package-fuzz");
    for other in ["app", "util"] {
        fs::remove_dir_all(scratch.0.join(other)).unwrap();
    }
    let pin = super::pinned::channel();
    scratch.write(
        "subrosa.toml",
        &format!(
            "[workspace]\nmembers = [\"fuzz\"]\n\n[domains.fuzz]\nmembers = [\"fuzz\"]\n\n[toolchain]\nchannel = \
             \"{pin}\"\n\n[package]\nname = \"parse\"\nversion = \"0.1.0\"\nlicense = \"MIT\"\ndescription = \
             \"Parses.\"\npublish = [\"crates-io\"]\n"
        ),
    );
    scratch.write(
        "src/lib.rs",
        "pub fn parse(data: &[u8]) -> usize {\n    data.len()\n}\n",
    );
    scratch.write(
        "fuzz/subrosa.toml",
        "[package]\nname = \"parse-fuzz\"\npublish = false\n\n[deps]\nparse = { path = \"..\" }\n\n\
         [crates.bytes]\nkind = \"fuzz\"\npath = \"fuzz_targets/bytes.rs\"\n",
    );
    scratch.write(
        "fuzz/fuzz_targets/bytes.rs",
        "fn main() {\n    parse::parse(b\"\");\n}\n",
    );
    scratch.write(".gitignore", "/store/\n/target/\n/cargo-home/\n");
    assert_eq!(scratch.sr(&["export"]).status.code(), Some(0));
    git::run(&scratch.0, &["init", "--quiet"]);
    git::run(&scratch.0, &["add", "."]);
    git::run(&scratch.0, &["commit", "--quiet", "-m", "one"]);
    let listed = listing(&scratch, "parse", &[]);
    assert_eq!(
        listed,
        [
            ".cargo_vcs_info.json",
            "Cargo.toml",
            "rust-toolchain.toml",
            "src/lib.rs"
        ]
    );
    let mut cargo = listing_of_cargo(&scratch.0, "parse");
    cargo.retain(|path| path != "Cargo.lock");
    assert_eq!(listed, cargo);
    assert_eq!(scratch.sr(&["package", "-p", "parse"]).status.code(), Some(0));
}

/// Contract: Cargo builds the archives of `sr package` as a consumer gets them from a
/// registry. `app` depends on the publishable member `util`, which depends on the publishable member `base`, so `sr
/// package -p app` gives three archives. It runs offline, so it reads no index, and each member record of `Cargo.lock`
/// takes the checksum of the archive of the member. A consumer of the pinned Cargo builds `app` offline from a local
/// registry that holds them, and `cargo install --locked` installs `app`, which prints its line. `cargo metadata
/// --locked` of the extracted `app` takes its `Cargo.lock` with no change. The root `[profile.release]` builds the
/// installed program, and a setting of one package too. On Unix a script with mode 0o755 extracts
/// with mode 0o755. Catches a header checksum that Cargo refuses, the build script left out of the published manifest,
/// a program with no profile, which `cargo install` builds with no `overflow-checks`,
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
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    let profile = "\n[profile.release]\nlto = \"thin\"\npanic = \"abort\"\noverflow-checks = true\n\n\
                   [profile.release.packages.base]\nopt-level = 1\n\n[profile.release.packages.absent]\nopt-level = 1\n";
    scratch.write("subrosa.toml", &(root + profile));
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
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
        stderr
    };
    cargo(&["build", "--offline"]);
    let consumer = scratch
        .0
        .join("consumer/target/debug")
        .join(format!("consumer{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(Command::new(consumer).output().unwrap().stdout, b"the table!");
    let installed = scratch.0.join("installed");
    let compiles = cargo(&[
        "install",
        "app",
        "--locked",
        "--offline",
        "--verbose",
        "--root",
        &installed.display().to_string(),
    ]);
    // The flags that Cargo gives rustc for the program and for the package with a setting of its own.
    for (krate, flags) in [
        (
            "--crate-name app ",
            &["opt-level=3", "lto=thin", "panic=abort", "overflow-checks=on"][..],
        ),
        (
            "--crate-name base ",
            &["opt-level=1", "panic=abort", "overflow-checks=on"],
        ),
    ] {
        let compile = |line: &&str| line.contains(krate) && !line.contains("build_script_build");
        let line = compiles.lines().rfind(compile).unwrap_or_else(|| panic!("{compiles}"));
        assert!(flags.iter().all(|flag| line.contains(flag)), "{krate}{flags:?}: {line}");
    }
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
        .map(|patch| {
            format!(
                "{{\"name\":\"util\",\"vers\":\"0.0.{patch}\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\"yanked\":false}}\n",
                "0".repeat(64)
            )
        })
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

/// Writes each release of `releases` of the package `name` into the fixture registry of `scratch`, and its tree into the
/// store: its version, the digit of its checksum, its edges in the index, and its source.
fn releases(scratch: &Scratch, name: &str, releases: &[(&str, char, &str, &str)]) {
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    let (first, second) = (name.get(0..2).unwrap(), name.get(2..4).unwrap());
    let mut lines = Vec::new();
    for (version, digit, edge, source) in releases {
        let deps = match edge.is_empty() {
            true => String::new(),
            false => format!(
                "{{\"name\":\"{edge}\",\"req\":\"^1.0.0\",\"features\":[],\"optional\":false,\
                 \"default_features\":true,\"target\":null,\"kind\":\"normal\"}}"
            ),
        };
        let checksum = |digits: usize| digit.to_string().repeat(digits);
        lines.push(format!(
            "{{\"name\":\"{name}\",\"vers\":\"{version}\",\"deps\":[{deps}],\"cksum\":\"{}\",\"features\":{{}},\
             \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            checksum(64)
        ));
        let tree = format!("store/src-v1/{name}-{version}-{}", checksum(32));
        let table = if edge.is_empty() {
            String::new()
        } else {
            format!("\n[dependencies]\n{edge} = \"1\"\n")
        };
        scratch.write(
            &format!("{tree}/Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2021\"\n{table}"),
        );
        scratch.write(&format!("{tree}/src/lib.rs"), source);
    }
    scratch.write(&format!("registry/{first}/{second}/{name}"), &lines.concat());
}

/// Contract: the archive of a package permits the versions of a dependency that its manifest permits, when the package
/// builds with the lowest of them in each feature set of `[policy] features`, or with all of its features when it names
/// no set. The other packages keep the versions of the lock in that check. Else the archive permits no version below
/// that of the lock, and SR4036 gives the requirement, the new one, and the reason: the first error of that check and its
/// feature set, a dependency that no check links on this host, or `--no-verify`. Catches a requirement that rises with no
/// message, one published as written though a permitted version fails, a check with the default features alone, a check
/// that turns on two features that exclude each other or stops on a program that its features turn off, a check of the
/// first set alone, a check that also lowers a package that the manifest does not name, and a pass that proves a
/// dependency of another target. Oracle: rustc, which finds `new` only in the source of `lower` 1.0.5, and the
/// requirements of the manifests, by hand.
#[test]
fn a_published_requirement_permits_each_version_that_a_check_proves() {
    let scratch = Scratch::new("package-lowest");
    fs::remove_file(scratch.0.join("app/src/main.rs")).unwrap();
    let (old, new) = ("pub fn old() {}\n", "pub fn old() {}\npub fn new() {}\n");
    releases(
        &scratch,
        "lower",
        &[
            ("1.0.0", '1', "", old),
            ("1.0.2", '2', "", old),
            ("1.0.5", '3', "", new),
        ],
    );
    releases(
        &scratch,
        "outer",
        &[
            ("1.0.0", '4', "lower", "pub use lower::old;\n"),
            ("1.0.5", '5', "lower", "pub use lower::old;\n"),
        ],
    );
    let index = format!("index={}", scratch.0.join("registry").display());
    // The package `app` with its dependencies and its library, and the versions of the lock from the member `pins`.
    let project = |deps: &str, library: &str, lower: &str| {
        scratch.root(&["app", "pins"], "");
        drop(fs::remove_file(scratch.0.join("subrosa.lock")));
        scratch.write(
            "pins/subrosa.toml",
            &format!("[package]\nname = \"pins\"\n\n[deps]\nlower = \"={lower}\"\nouter = \"=1.0.5\"\n"),
        );
        scratch.write("pins/src/lib.rs", "");
        scratch.write(
            "app/subrosa.toml",
            &format!(
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nlicense = \"MIT\"\ndescription = \"Calls it.\"\n\
                 publish = [\"crates-io\"]\n\n{deps}"
            ),
        );
        scratch.write("app/src/lib.rs", library);
    };
    let package = |args: &[&str]| {
        let output = scratch.sr(&[&["package", "-p", "app", "--set", &index], args].concat());
        let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
        assert_eq!(output.status.code(), Some(0), "{stderr}");
        let manifest = archived(&scratch.0.join("target/package/app-0.1.0.crate"), "Cargo.toml");
        let at = stderr.find("warning[SR4036]");
        let warning = at
            .and_then(|at| stderr.get(at..))
            .map(|text| text.split("\n\n").next().unwrap().to_owned());
        (manifest, warning.unwrap_or_default())
    };
    let raised = "warning[SR4036]: the archive of `app` raises a requirement of its manifest\n  = note: `lower`: `^1.0.0` \
                  becomes `^1.0.5`, the version of the lock\n";
    // The package needs no version above 1.0.0.
    project("[deps]\nlower = \"1.0.0\"\n", "pub use lower::old;\n", "1.0.5");
    let (manifest, warning) = package(&[]);
    assert_eq!(
        (manifest.contains("lower = { version = \"^1.0.0\" }"), &*warning),
        (true, ""),
        "{manifest}"
    );
    let (manifest, warning) = package(&["--no-verify"]);
    let reason = "  = note: `--no-verify` makes no check with a lower version\n";
    assert!(manifest.contains("lower = { version = \"^1.0.5\" }"), "{manifest}");
    assert!(warning.starts_with(&format!("{raised}{reason}")), "{warning}");
    // It needs 1.0.5, first in each build, then with a feature that no default turns on.
    let failed = |set: &str, line: u8| {
        let place = format!("app-0.1.0/src/lib.rs:{line}").replace('/', std::path::MAIN_SEPARATOR_STR);
        format!(
            "{raised}  = note: the check of `app` in the feature context `{set}` with the lowest permitted versions fails: \
             error[E0432]: unresolved import `lower::new` ({place})\n"
        )
    };
    let optional = "[deps]\nlower = { version = \"1.0.0\", optional = true }\n\n[features]\nmore = [\"dep:lower\"]\n";
    for (deps, library) in [
        ("[deps]\nlower = \"1.0.0\"\n", "pub use lower::new;\n"),
        (optional, "#[cfg(feature = \"more\")] pub use lower::new;\n"),
    ] {
        project(deps, library, "1.0.5");
        let (manifest, warning) = package(&[]);
        assert!(manifest.contains("lower = { version = \"^1.0.5\""), "{manifest}");
        assert!(warning.starts_with(&failed("all", 1)), "{warning}");
    }
    // No build takes both features, so the package names the two sets that build. First neither needs 1.0.5, then only
    // the second one. The program needs a feature of the first.
    let sets = "[deps]\nlower = \"1.0.0\"\n\n[crates.tool]\nkind = \"bin\"\npath = \"src/tool.rs\"\nrequires = [\"left\"]\n\n\
                [features]\nleft = []\nright = []\n\n[policy]\nfeatures = [\"left\", \"right\"]\n";
    let exclusive = "#[cfg(all(feature = \"left\", feature = \"right\"))]\ncompile_error!(\"select one\");\n";
    scratch.write("app/src/tool.rs", "fn main() {}\n");
    project(sets, &format!("{exclusive}pub use lower::old;\n"), "1.0.5");
    let (manifest, warning) = package(&[]);
    assert_eq!(
        (manifest.contains("lower = { version = \"^1.0.0\" }"), &*warning),
        (true, ""),
        "{manifest}"
    );
    project(
        sets,
        &format!("{exclusive}#[cfg(feature = \"right\")] pub use lower::new;\n"),
        "1.0.5",
    );
    let (manifest, warning) = package(&[]);
    assert!(manifest.contains("lower = { version = \"^1.0.5\" }"), "{manifest}");
    assert!(warning.starts_with(&failed("feature:right", 3)), "{warning}");
    // No host of the tests has these targets. One line names the requirement of both.
    let foreign = "[deps]\nlower = [{ version = \"1.0.0\", when = 'cfg(target_os = \"wasi\")' }, { version = \"1.0.0\", \
                   when = 'cfg(target_os = \"hermit\")' }]\n";
    project(foreign, "", "1.0.5");
    let (manifest, warning) = package(&[]);
    let reason = "  = note: no check of `app` on this host links it, so none proves a lower version\n";
    assert!(manifest.contains("lower = { version = \"^1.0.5\" }"), "{manifest}");
    assert!(warning.starts_with(&format!("{raised}{reason}")), "{warning}");
    // `outer` takes its lowest version, and `lower`, which `app` does not name, that of the lock.
    project("[deps]\nouter = \"1.0.0\"\n", "pub use outer::old;\n", "1.0.2");
    let known = roots(&scratch);
    let (manifest, warning) = package(&[]);
    assert_eq!(
        (manifest.contains("outer = { version = \"^1.0.0\" }"), &*warning),
        (true, ""),
        "{manifest}"
    );
    let added: Vec<_> = roots(&scratch)
        .into_iter()
        .filter(|root| !known.contains(root))
        .collect();
    let [root] = &added[..] else {
        panic!("{added:?}");
    };
    let lock = fs::read_to_string(root.join("subrosa.lock")).unwrap();
    for (package, version) in [("lower 1", "1.0.2"), ("outer 1", "1.0.0")] {
        let entry = format!("[package.\"{package}\"]\nversion = \"{version}\"\n");
        assert!(lock.contains(&entry), "{lock}");
    }
}

/// The scratch roots of the checks with the lowest versions in `scratch`.
fn roots(scratch: &Scratch) -> Vec<PathBuf> {
    (fs::read_dir(scratch.0.join("target/package")).unwrap().flatten())
        .map(|entry| entry.path())
        .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with("lowest-"))
        .collect()
}

/// Contract: a tool builds with the release profile of its own package, as `cargo install` builds it. The
/// `[profile.release]` of the project does not change it. Catches a tool with the settings of the project, which prints
/// no check here, and one with no profile at all. Oracle: the `cfg` of rustc for the profile of the package.
#[test]
fn a_tool_takes_the_release_profile_of_its_own_package() {
    let scratch = Scratch::new("tool-profile");
    scratch.root(
        &["util"],
        "\n[tools]\nprobe = \"1\"\n\n[profile.release]\npanic = \"abort\"\n",
    );
    let source = "fn main() {\n    print!(\"{} {}\", cfg!(debug_assertions), cfg!(panic = \"abort\"));\n}\n";
    releases(&scratch, "probe", &[("1.0.0", '6', "", "")]);
    let tree = format!("store/src-v1/probe-1.0.0-{}", "6".repeat(32));
    scratch.write(
        &format!("{tree}/Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[profile.release]\n\
         debug-assertions = true\n",
    );
    scratch.write(&format!("{tree}/src/main.rs"), source);
    let index = format!("index={}", scratch.0.join("registry").display());
    let output = scratch.sr(&["tool", "run", "probe", "--set", &index]);
    assert_eq!(
        (output.status.code(), &*output.stdout),
        (Some(0), &b"true false"[..]),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Contract: a release that runs again on a later commit keeps each version that the registry holds with the same files.
/// Its outcome is `present`, no request changes the registry, and the archive in the registry still names its own commit.
/// A changed file of the package is SR7009. Catches a comparison of the archives by their bytes alone, where each later
/// commit makes each published version SR7009. Oracle: the files of the two commits, and the count of the requests of a
/// change to the registry.
#[test]
fn a_published_version_stays_present_on_a_later_commit() {
    let scratch = Scratch::new("publish-again");
    let local = Registry::new(&scratch.0.join("registry"), "the token");
    publishing(&scratch, &local.index);
    scratch.write(".gitignore", "/store/\n/target/\n/registry/\n");
    git::run(&scratch.0, &["init", "--quiet"]);
    let publish = |message: &str| {
        git::run(&scratch.0, &["add", "."]);
        git::run(&scratch.0, &["commit", "--quiet", "--allow-empty", "-m", message]);
        let output = scratch.sr(&["publish", "-p", "util", "--token", "the token", "--format", "json"]);
        let outcomes: Vec<String> = publishes(&output.stdout).into_iter().map(|record| record.1).collect();
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        (
            output.status.code(),
            outcomes,
            stdout.contains("SR7009"),
            local.changes(),
        )
    };
    // The first run writes the lock, and the archive holds no file of it.
    scratch.lock();
    assert_eq!(publish("one"), (Some(0), vec!["published".to_owned()], false, 1));
    let listed = local.file("util");
    scratch.write("app/README.md", "# app\n\nMore.\n");
    assert_eq!(publish("two"), (Some(0), vec!["present".to_owned()], false, 1));
    assert_eq!(local.file("util"), listed);
    scratch.write(
        "util/src/lib.rs",
        "pub fn exclaim(text: &str) -> String {\n    format!(\"{text}?\")\n}\n",
    );
    assert_eq!(publish("three"), (Some(1), Vec::new(), true, 1));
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
            .filter(|line| line.starts_with(r#"{"type":"diagnostic","severity":"error","#))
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
