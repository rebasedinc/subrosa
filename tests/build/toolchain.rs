//! `sr run`, and the tools and views of the locked toolchain.

use super::Scratch;
use super::age;
use super::json::Json;
use super::origin;
use super::pinned;
#[cfg(unix)]
use super::records;
#[cfg(unix)]
use super::scratch;
use super::summary;
#[cfg(unix)]
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

/// Contract: builds only the selected crate, copies it into `target/debug`, and runs it there. Preserves every argument
/// after `--`, including non-UTF-8 arguments. Its first argument is its path below the working directory, with `./`
/// before a bare name. subrosa exits with the code of the program. The program receives compile package variables and
/// build-script compile variables. Dynamic-library search follows Cargo order: build-script search paths,
/// final-artifact directory, target library directory, then user value. A search path of a build script counts when it
/// is at or below the profile directory of the run. Cargo takes each one below `target/<profile>`
/// (`filter_dynamic_search_path`). On macOS without a user value, appends dynamic-linker defaults. It gets the `cargo`
/// of the toolchain as `CARGO`, as `cargo run` gives its own, and no child of subrosa. Programs and build scripts find
/// toolchain tools first in `PATH`, before user `rustc`. A user `rustc` that is a proxy of rustup stays first, and the
/// tools come last. They receive `RUSTUP_TOOLCHAIN` and `RUSTFMT`. A warm run writes nothing into the state. Selection:
/// `--bin`, `--example`, the `default-run` of the root package, or else the one binary. SR4006 for two binaries and for
/// one that no root package has, and SR4003 for a package that does not exist. Catches builds of unselected crates,
/// changed or lost arguments, and first arguments resolved through `PATH`. Catches lost exit codes or variables and
/// `CARGO` naming subrosa. Catches lost library directories or user paths, defaults added beside user values, and
/// defaults added on Linux. Catches a search path that counts only in `OUT_DIR`, and one that counts in each place of
/// the output directory. Catches scripts or programs using user `rustc` and programs inheriting guardian or flush
/// children. Catches tools before a proxy, where `cargo +nightly` is no command of `cargo`. Catches unreadable
/// persisted values causing warm recomputation and state writes. Catches incorrect crate selection or errors. Oracle:
/// the final artifact rules and the oracle of Cargo (`fill_env`), and the order of rustup (`Toolchain::set_ldpath`).
/// Cargo passes the crate root with native separators. The program prints `file!()` to catch a changed source name.
/// `other` needs `util`, the build script of its package, and itself: four actions.
#[test]
fn sr_run_runs_one_crate_with_the_environment_of_cargo_run() {
    let scratch = Scratch::new("run");
    let script = "fn main() {\n    let libs = format!(\"{}/libs\", std::env::var(\"OUT_DIR\").unwrap());\n    \
                  std::fs::create_dir_all(&libs).unwrap();\n    println!(\"cargo::rustc-env=FROM_SCRIPT=yes\");\n    \
                  println!(\"cargo::rustc-link-search=native={libs}\");\n    \
                  let profile = std::path::Path::new(&libs).ancestors().nth(4).unwrap();\n    \
                  for beside in [profile.join(\"gn_out\"), profile.parent().unwrap().join(\"outside\")] {\n        \
                  std::fs::create_dir_all(&beside).unwrap();\n        \
                  println!(\"cargo::rustc-link-search=native={}\", beside.display());\n    }\n    \
                  let rustc = std::process::Command::new(\"rustc\").arg(\"-V\").output().unwrap();\n    \
                  println!(\"cargo::rustc-env=SCRIPT_RUSTC={}\", String::from_utf8(rustc.stdout).unwrap().trim());\n}\n";
    scratch.write("app/build.rs", script);
    let program = r#"fn main() {
    let args: Vec<String> = std::env::args_os().map(|arg| arg.to_string_lossy().into_owned()).collect();
    let var = |name: &str| std::env::var_os(name).map(|value| value.to_string_lossy().into_owned());
    let libraries = match () {
        () if cfg!(windows) => "PATH",
        () if cfg!(target_os = "macos") => "DYLD_FALLBACK_LIBRARY_PATH",
        () => "LD_LIBRARY_PATH",
    };
    #[cfg(unix)]
    let children = {
        unsafe extern "C" {
            fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
        }
        // SAFETY: a wait for any child, with no status, that does not block.
        unsafe { waitpid(-1, std::ptr::null_mut(), 1) }
    };
    #[cfg(windows)]
    let children = -1;
    println!("{}", args[0]);
    println!("{} {} {}", util::greet(), args[1..].join("|"), file!());
    println!("{:?} {:?} {:?} {children}", var("CARGO_PKG_NAME"), var("FROM_SCRIPT"), var("CARGO"));
    println!("{}", var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let tools = [var("SCRIPT_RUSTC"), var("RUSTUP_TOOLCHAIN"), var("RUSTFMT")].map(Option::unwrap_or_default);
    println!("{}|{}", tools.join("|"), var("PATH").unwrap_or_default());
    for path in std::env::split_paths(&std::env::var_os(libraries).unwrap_or_default()) {
        println!("{}", path.display());
    }
    std::process::exit(3);
}
"#;
    scratch.write("app/src/bin/other.rs", program);
    scratch.write("app/examples/demo.rs", "fn main() {\n    println!(\"demo\");\n}\n");
    let user = scratch.0.join("user-libraries");
    let library_variable = if cfg!(target_os = "macos") {
        "DYLD_FALLBACK_LIBRARY_PATH"
    } else {
        "LD_LIBRARY_PATH"
    };
    // A `rustc` of the user comes first in `PATH`: a copy of subrosa with its own version line.
    let fake = scratch.0.join("fake");
    let tool = |name: &str| fake.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    fs::create_dir_all(&fake).unwrap();
    fs::copy(crate::support::executable(), tool("rustc")).unwrap();
    let mut path = vec![fake.clone()];
    path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    age(&scratch.0);
    let mut command = scratch.command(&["run", "--bin", "other", "--", "one", "two words", "--flag"]);
    command.env("PATH", std::env::join_paths(&path).unwrap());
    #[cfg(unix)]
    command.arg(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b"x\xffy"));
    if cfg!(unix) {
        command.env(library_variable, &user);
    }
    let ran = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert_eq!(
        (ran.status.code(), summary(&ran)),
        (Some(3), "profile=dev · 4 compiled, 0 reused\n".to_owned()),
        "{stderr}"
    );
    assert!(
        stderr.lines().any(|line| line.starts_with("build        passed ")),
        "{stderr}"
    );
    let stdout = String::from_utf8(ran.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    let other = format!("other{}", std::env::consts::EXE_SUFFIX);
    let words = if cfg!(unix) {
        "one|two words|--flag|x\u{fffd}y"
    } else {
        "one|two words|--flag"
    };
    let first = Path::new("target").join("debug").join(&other).display().to_string();
    let source = Path::new("app").join("src").join("bin").join("other.rs");
    let sysroot = Path::new(lines[4].split('|').nth(1).unwrap());
    let cargo = sysroot
        .join("bin")
        .join(format!("cargo{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(
        lines[..3],
        [
            first,
            format!("hi {words} {}", source.display()),
            format!(r#"Some("app") Some("yes") Some({:?}) -1"#, cargo.to_str().unwrap())
        ]
    );
    let canonical = |path: &Path| fs::canonicalize(path).unwrap();
    assert_eq!(canonical(Path::new(lines[3])), canonical(&scratch.0.join("app")));
    let debug = scratch.0.join("target/debug");
    // The build script and the program find the tools of the toolchain first.
    let tools: Vec<&str> = lines[4].split('|').collect();
    assert!(tools[0].starts_with("rustc "), "{tools:?}");
    let bin = Path::new(tools[1]).join("bin");
    assert_eq!(
        Path::new(tools[2]),
        bin.join(format!("rustfmt{}", std::env::consts::EXE_SUFFIX))
    );
    let libraries: Vec<&Path> = lines[5..].iter().map(Path::new).collect();
    // Cargo gives each search path at or below `target/<profile>`: `libs` in `OUT_DIR`, and `gn_out` beside `build`.
    // `outside` is beside the profile directory, so no entry names it.
    let stored = |library: &Path| canonical(library).starts_with(canonical(&scratch.0.join("store")));
    assert!(
        libraries[0].ends_with("out/libs") && stored(libraries[0]),
        "{libraries:?}"
    );
    assert!(
        libraries[1].ends_with("debug/gn_out") && stored(libraries[1]),
        "{libraries:?}"
    );
    assert_eq!(canonical(libraries[2]), canonical(&debug));
    assert!(libraries[3].ends_with("lib") && libraries[3].to_string_lossy().contains("rustlib"));
    if cfg!(unix) {
        assert_eq!(libraries[4..], [user.as_path()]);
    }
    // On Windows, the directories of dynamic libraries come before these.
    let found: Vec<PathBuf> = std::env::split_paths(tools[3]).collect();
    assert!(
        found.ends_with(&[vec![bin.clone()], path.clone()].concat()),
        "{found:?}"
    );
    let mut placed: Vec<String> = (fs::read_dir(&debug).unwrap())
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| !name.ends_with(".pdb"))
        .collect();
    placed.sort();
    assert_eq!(placed, std::slice::from_ref(&other));
    // A warm run writes nothing into the state.
    let state = || {
        let workspace = fs::read_dir(scratch.0.join("store/state")).unwrap().next().unwrap();
        let mut files = fs::read_dir(workspace.unwrap().path())
            .unwrap()
            .map(|entry| entry.unwrap().path());
        let state = |path: &PathBuf| {
            path.extension().is_none() && path.file_name().unwrap().to_str().unwrap().starts_with("state-")
        };
        fs::read(files.find(state).unwrap()).unwrap()
    };
    let saved = state();
    assert_eq!((command.output().unwrap().status.code(), state()), (Some(3), saved));
    // `rustup` beside the `rustc` of the user is the same file, so that `rustc` is a proxy. The script runs it.
    fs::hard_link(tool("rustc"), tool("rustup")).unwrap();
    scratch.write("app/build.rs", &script.replace("\"-V\"", "\"--version\""));
    let stdout = String::from_utf8(command.output().unwrap().stdout).unwrap();
    let proxied: Vec<&str> = stdout.lines().nth(4).unwrap().split('|').collect();
    let mut rustc = Command::new(tool("rustc"));
    let proxy = rustc.env_clear().arg("--version").output().unwrap();
    assert!(proxy.status.success());
    assert_eq!(proxied[0], String::from_utf8(proxy.stdout).unwrap().trim());
    let found: Vec<PathBuf> = std::env::split_paths(proxied[3]).collect();
    assert!(found.ends_with(&[path, vec![bin]].concat()), "{found:?}");
    let bare = scratch
        .command(&["run", "--bin", "other"])
        .current_dir(&debug)
        .output()
        .unwrap();
    let bare = String::from_utf8(bare.stdout).unwrap();
    assert_eq!(
        bare.lines().next(),
        Some(Path::new(".").join(&other).display().to_string().as_str())
    );
    // With no value of the user, macOS adds the defaults of its dynamic linker, and Linux adds nothing.
    if cfg!(unix) {
        let defaults = String::from_utf8(scratch.sr(&["run", "--bin", "other"]).stdout).unwrap();
        let tail = match cfg!(target_os = "macos") {
            true => "\n/usr/local/lib\n/usr/lib\n".to_owned(),
            false => format!("\n{}\n", libraries[3].display()),
        };
        assert!(defaults.ends_with(&tail), "{defaults}");
    }

    for (args, error) in [
        (
            &["run"][..],
            "error[SR4006]: the root packages have 2 crates that `sr run` can run\n",
        ),
        (
            &["run", "--bin", "nope"],
            "error[SR4006]: no root package has the binary `nope`\n",
        ),
        (&["run", "-p", "nope"], "error[SR4003]: no member is named `nope`\n"),
    ] {
        let failed = scratch.sr(args);
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert_eq!(failed.status.code(), Some(1), "{stderr}");
        assert!(stderr.starts_with(error), "{stderr}");
    }
    let demo = scratch.sr(&["run", "--example", "demo"]);
    assert_eq!((demo.status.code(), demo.stdout), (Some(0), b"demo\n".to_vec()));
    assert!(
        debug
            .join("examples")
            .join(format!("demo{}", std::env::consts::EXE_SUFFIX))
            .exists()
    );
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\ndefault-run = \"app\"\n\n[deps]\nutil = true\n",
    );
    let app = scratch.sr(&["run"]);
    assert_eq!((app.status.code(), app.stdout), (Some(0), b"hi\n".to_vec()));
}

/// The target of the guest in a private dist ([`pinned_dist`]).
#[cfg(unix)]
const WASM: &str = "wasm32-unknown-unknown";

/// Writes `bytes` to `path` as one gzip member, and gives the SHA-256 of the file. Each deflate block is stored
/// (RFC 1951, Section 3.2.4), because the `sr` of a test has no optimization and inflates the 0.9 GiB of a dist slowly.
fn stored(mut bytes: impl std::io::Read, path: &Path) -> subrosa::digest::Sha256 {
    use std::io::Write as _;
    let mut file = fs::File::create(path).unwrap();
    let mut hash = subrosa::digest::Sha256Stream::default();
    let mut put = |bytes: &[u8]| {
        hash.update(bytes);
        file.write_all(bytes).unwrap();
    };
    put(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff]);
    let (mut crc, mut length) = (subrosa::digest::Crc32::default(), 0_u32);
    let mut block = vec![0; usize::from(u16::MAX)];
    loop {
        // The end of the bytes gives the last block, which is empty.
        let size = u16::try_from(bytes.read(&mut block).unwrap()).unwrap();
        let ([low, high], data) = (size.to_le_bytes(), &block[..usize::from(size)]);
        put(&[u8::from(data.is_empty()), low, high, !low, !high]);
        put(data);
        crc.update(data);
        length = length.wrapping_add(size.into());
        if data.is_empty() {
            break;
        }
    }
    put(&crc.value().to_le_bytes());
    put(&length.to_le_bytes());
    hash.digest()
}

/// Writes into `dir` a dist of the pinned toolchain: its `rustc`, the `rust-std`, the `cargo`, the `rustfmt`, and the
/// `clippy` of its host, and its `rust-src`, each from the files of the rustup list of the component, with the channel
/// manifest of its date and its `.sha256` file. As in the manifests of the dist, `rustfmt` and `clippy` are renames of
/// their `-preview` packages. `more` names other components of the host. A host of the tests can lack the `rust-std` of
/// [`WASM`], so its one library is empty here, and only a crate without `core` compiles with it. Gives the host.
#[cfg(unix)]
fn pinned_dist(dir: &Path, more: &[&str]) -> String {
    let sysroot = Path::new(pinned::sysroot());
    let verbose = Command::new(sysroot.join("bin/rustc")).arg("-vV").output().unwrap();
    let verbose = String::from_utf8(verbose.stdout).unwrap();
    let field = |name: &str| {
        (verbose.lines())
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
            .unwrap()
    };
    let (host, commit) = (field("host"), field("commit-hash"));
    let date = pinned::channel().strip_prefix("nightly-").unwrap();
    // An archive holds `<top>/<component>/<path>`, as the dist writes it. The link `<top>/<component>` names the
    // sysroot, so tar reads each file of the list of the component in place.
    let (dist, staged) = (dir.join(date), dir.join("staged"));
    fs::create_dir_all(&dist).unwrap();
    let mut manifest = format!(
        "manifest-version = \"2\"\ndate = \"{date}\"\n\n[pkg.rustc]\nversion = \"{}\"\ngit_commit_hash = \"{commit}\"\n",
        field("release")
    );
    let (empty, library) = (dir.join("empty"), format!("lib/rustlib/{WASM}/lib/libstd-0.rlib"));
    fs::create_dir_all(empty.join(&library).parent().unwrap()).unwrap();
    fs::write(empty.join(&library), "").unwrap();
    let list = empty.join(format!("lib/rustlib/manifest-rust-std-{WASM}"));
    fs::write(list, format!("file:{library}\n")).unwrap();
    let components = [
        ("rustc", host),
        ("rust-std", host),
        ("cargo", host),
        ("rustfmt-preview", host),
        ("clippy-preview", host),
        ("rust-src", "*"),
        ("rust-std", WASM),
    ];
    for (component, target) in components.into_iter().chain(more.iter().map(|&name| (name, host))) {
        let (top, list) = match target {
            "*" => (format!("{component}-nightly"), format!("manifest-{component}")),
            _ => (
                format!("{component}-nightly-{target}"),
                format!("manifest-{component}-{target}"),
            ),
        };
        let from = if target == WASM { &empty } else { sysroot };
        fs::create_dir_all(staged.join(&top)).unwrap();
        std::os::unix::fs::symlink(from, staged.join(&top).join(component)).unwrap();
        let listed = fs::read_to_string(from.join("lib/rustlib").join(list)).unwrap();
        let files = (listed.lines()).filter_map(|line| line.strip_prefix("file:"));
        let mut tar = Command::new("tar")
            .args(["-cf", "-"])
            .args(files.map(|file| format!("{top}/{component}/{file}")))
            .current_dir(&staged)
            .env("COPYFILE_DISABLE", "1")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let hash = stored(tar.stdout.take().unwrap(), &dist.join(format!("{top}.tar.gz"))).hex();
        assert!(tar.wait().unwrap().success());
        writeln!(
            manifest,
            "\n[pkg.{component}.target.\"{target}\"]\navailable = true\n\
             url = \"https://static.rust-lang.org/dist/{date}/{top}.tar.gz\"\nhash = \"{}\"",
            hash.digits(64)
        )
        .unwrap();
    }
    for tool in ["rustfmt", "clippy"] {
        writeln!(manifest, "\n[renames.{tool}]\nto = \"{tool}-preview\"").unwrap();
    }
    let digest = subrosa::digest::Sha256::of(manifest.as_bytes()).hex();
    fs::write(dist.join("channel-rust-nightly.toml"), &manifest).unwrap();
    let named = format!("{}  channel-rust-nightly.toml\n", digest.digits(64));
    fs::write(dist.join("channel-rust-nightly.toml.sha256"), named).unwrap();
    host.to_owned()
}

/// `sr --format json <word>` in `project`, with the store and the dist of `scratch`. An empty home of rustup keeps
/// the install path: rustup's sysroot of the same release would serve the build.
#[cfg(unix)]
fn installing(scratch: &Path, project: &Path, word: &str) -> Command {
    let mut command = crate::support::sr(project);
    command
        .args(["--set", &format!("store={}", scratch.join("store").display())])
        .args(["--set", &format!("dist={}", scratch.join("dist").display())])
        .args(["--format", "json", word])
        .env("RUSTUP_HOME", scratch.join("rustup"));
    super::cargo::host(&mut command);
    command
}

/// Contract: a toolchain that subrosa installs holds the `cargo`, the `rustfmt`, and the `clippy` of its channel
/// manifest. With no rustup, a build script and a test that run the `cargo` of `PATH` run that cargo.
/// `RUSTUP_TOOLCHAIN` names a sysroot that holds it. A test gets that cargo as `CARGO` too, as `cargo test` gives it,
/// and starts it with `env!("CARGO")`. So `cargo metadata` gives a test the root of its workspace, as insta asks it. A
/// test that runs `rustfmt` or `cargo clippy` runs those of that sysroot, as under the default profile of rustup. The
/// editor formats a draft with the rustfmt of that sysroot. Catches a sysroot with no `cargo`: a proxy of rustup then
/// fails on Linux and Windows, and takes another toolchain on macOS. Catches a sysroot with no `rustfmt`. Catches a test
/// with no `CARGO`, which panics where it reads `CARGO`, and a test whose `env!("CARGO")` starts `sr`. Catches an editor
/// that knows only the toolchains of rustup and of the machine keys. Oracle: a dist that the test writes from the files
/// of the pinned toolchain, by the file list of each rustup component, so each tool below the store comes from that dist.
#[cfg(unix)]
#[test]
fn a_build_script_and_a_test_run_the_tools_of_the_locked_toolchain() {
    let scratch = scratch::Scratch::new("cargo-of-the-lock").unwrap();
    let more: &[&str] = if cfg!(feature = "toolchain") {
        &["rustc-dev"]
    } else {
        &[]
    };
    let host = pinned_dist(&scratch.join("dist"), more);
    let project = scratch.join("probe");
    let write = |path: &str, text: &str| {
        fs::create_dir_all(project.join(path).parent().unwrap()).unwrap();
        fs::write(project.join(path), text).unwrap();
    };
    let pin = pinned::channel();
    let rustfmt = super::RUSTFMT;
    write(
        "subrosa.toml",
        &format!("[package]\nname = \"probe\"\n\n[toolchain]\nchannel = \"{pin}\"\n{rustfmt}"),
    );
    // The Cargo manifest that `cargo metadata` reads, as an imported project keeps it.
    write(
        "Cargo.toml",
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    // The first program of a name in `PATH`: the program that `Command::new(name)` starts.
    let first = "fn first(name: &str) -> std::path::PathBuf {\n    let path = std::env::var_os(\"PATH\").unwrap();\n    \
                 let mut found = std::env::split_paths(&path).map(|dir| dir.join(name));\n    \
                 found.find(|file| file.is_file()).unwrap().canonicalize().unwrap()\n}\n";
    write(
        "build.rs",
        &format!(
            "{first}\nfn main() {{\n    \
             let version = std::process::Command::new(\"cargo\").arg(\"--version\").output().unwrap();\n    \
             assert!(version.status.success(), \"{{}}\", String::from_utf8_lossy(&version.stderr));\n    \
             println!(\"cargo:rustc-env=SCRIPT_CARGO={{}}\", first(\"cargo\").display());\n}}\n"
        ),
    );
    // The test of the library, which `sr test` runs in the directory of its package.
    write(
        "src/lib.rs",
        &format!(
            "#[cfg(test)]\n{first}\n#[test]\nfn cargo_of_the_lock() {{\n    \
             use std::{{env, path::Path, process::Command}};\n    \
             let views = Path::new(&env::var_os(\"VIEWS\").unwrap()).canonicalize().unwrap();\n    \
             let script = env!(\"SCRIPT_CARGO\");\n    \
             assert!(Path::new(script).starts_with(&views), \"{{script}}\");\n    \
             assert!(first(\"cargo\").starts_with(&views), \"{{}}\", first(\"cargo\").display());\n    \
             let toolchain = env::var_os(\"RUSTUP_TOOLCHAIN\").unwrap();\n    \
             assert_eq!(Path::new(&toolchain).join(\"bin/cargo\").canonicalize().unwrap(), first(\"cargo\"));\n    \
             let cargo = Path::new(&env::var_os(\"CARGO\").unwrap()).canonicalize().unwrap();\n    \
             assert_eq!(cargo, first(\"cargo\"));\n    \
             let version = |cargo: &str| Command::new(cargo).arg(\"--version\").output().unwrap().stdout;\n    \
             assert_eq!(version(env!(\"CARGO\")), version(\"cargo\"));\n    \
             let dir = Path::new(&env::var_os(\"CARGO_MANIFEST_DIR\").unwrap()).canonicalize().unwrap();\n    \
             let args = [\"metadata\", \"--no-deps\", \"--format-version=1\"];\n    \
             let metadata = Command::new(\"cargo\").args(args).current_dir(&dir).output().unwrap();\n    \
             let stdout = String::from_utf8(metadata.stdout).unwrap();\n    \
             let root = format!(\"\\\"workspace_root\\\":\\\"{{}}\\\"\", dir.display());\n    \
             assert!(stdout.contains(&root), \"{{stdout}}{{}}\", String::from_utf8_lossy(&metadata.stderr));\n}}\n\
             #[test]\nfn tools_of_the_lock() {{\n    \
             use std::{{env, path::Path, process::Command}};\n    \
             let views = Path::new(&env::var_os(\"VIEWS\").unwrap()).canonicalize().unwrap();\n    \
             let bin = Path::new(&env::var_os(\"RUSTUP_TOOLCHAIN\").unwrap()).join(\"bin\");\n    \
             for tool in [\"rustfmt\", \"cargo-clippy\"] {{\n        \
             assert_eq!(bin.join(tool).canonicalize().unwrap(), first(tool));\n        \
             assert!(first(tool).starts_with(&views), \"{{}}\", first(tool).display());\n    }}\n    \
             let formats = Command::new(\"rustfmt\").arg(\"--version\").status().unwrap();\n    \
             let lints = Command::new(\"cargo\").args([\"clippy\", \"--version\"]).status().unwrap();\n    \
             assert_eq!((formats.success(), lints.success()), (true, true));\n}}\n"
        ),
    );
    let output = installing(&scratch, &project, "test")
        .env("PATH", "/usr/bin:/bin")
        .env("VIEWS", scratch.join("store/toolchains-v1/sysroots"))
        .output()
        .unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let cases: Vec<String> = (records(&stdout, "case").into_iter().map(Json::parse))
        .map(|case| ["name", "outcome"].map(|key| case.get(key).text()).join(" "))
        .collect();
    assert_eq!(
        (output.status.code(), cases),
        (
            Some(0),
            vec![
                "cargo_of_the_lock passed".to_owned(),
                "tools_of_the_lock passed".to_owned()
            ]
        ),
        "{stdout}{stderr}"
    );
    a_release_has_one_key(&scratch, &host);
    #[cfg(feature = "toolchain")]
    {
        let mut server = super::lsp::Server::of(installing(&scratch, &project, "lsp"));
        server.initialize("utf-16");
        let reply = server.formats(&super::lsp::uri_of(&project.join("src/lib.rs")), "fn  f() {}\n");
        assert!(reply.contains(r#""newText":"fn f() {}\n""#), "{reply}");
        server.close();
        one_save_gives_the_facts(&scratch, &project);
    }
}

/// Contract: a Rust release has one key from subrosa and from rustup. So a developer with rustup takes what a machine
/// without it compiled, such as the records of CI in a team store. A file that the user put into the library or changed
/// gives another key, also when rustup adds a component later. Catches a key for each installer, and a result of the
/// release for a library that is not of it. Oracle: a view of subrosa has the files and the lists of rustup, so it is a
/// toolchain of rustup in a home of rustup. The package is one unit, and each build compiles it or takes an earlier result.
#[cfg(unix)]
fn a_release_has_one_key(scratch: &Path, host: &str) {
    let project = scratch.join("plain");
    let pin = pinned::channel();
    fs::create_dir_all(project.join("src")).unwrap();
    let manifest = format!("[package]\nname = \"plain\"\n\n[toolchain]\nchannel = \"{pin}\"\n");
    fs::write(project.join("subrosa.toml"), manifest).unwrap();
    fs::write(project.join("src/lib.rs"), "pub fn one() -> u8 {\n    1\n}\n").unwrap();
    let says = |words: &[&str], expected: &str| {
        let ran = installing(scratch, &project, words[0])
            .args(&words[1..])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&ran.stdout).into_owned() + &String::from_utf8_lossy(&ran.stderr);
        assert!(said.contains(expected), "{expected}: {said}");
    };
    let (compiled, reused) = ("\"compiled\":1,\"reused\":0", "\"compiled\":0,\"reused\":1");
    says(&["build"], compiled);
    let mut views = fs::read_dir(scratch.join("store/toolchains-v1/sysroots")).unwrap();
    let view = views.find_map(|view| Some(view.unwrap().path()).filter(|view| view.join("bin/rustc").exists()));
    let home = scratch.join("rustup");
    fs::create_dir_all(home.join("toolchains")).unwrap();
    let sysroot = home.join("toolchains").join(format!("{pin}-{host}"));
    std::os::unix::fs::symlink(view.unwrap(), &sysroot).unwrap();
    says(&["query", "toolchain"], "\"origin\":\"local\"");
    says(&["build"], reused);
    let library = sysroot.join("lib/rustlib").join(host).join("lib");
    fs::write(library.join("libword.rlib"), "").unwrap();
    says(&["build"], compiled);
    fs::remove_file(library.join("libword.rlib")).unwrap();
    says(&["build"], reused);
    let mut files = fs::read_dir(&library).unwrap().map(|file| file.unwrap().path());
    let unused = files
        .find(|file| file.display().to_string().contains("libproc_macro-"))
        .unwrap();
    let released = scratch.join("released.rlib");
    fs::rename(&unused, &released).unwrap();
    fs::write(&unused, "").unwrap();
    // As `rustup component add` after that change.
    let manifest = sysroot.join("lib/rustlib/multirust-channel-manifest.toml");
    fs::write(&manifest, fs::read(&manifest).unwrap()).unwrap();
    says(&["build"], compiled);
    fs::rename(released, unused).unwrap();
    fs::remove_dir_all(home).unwrap();
}

/// Contract: a toolchain with no `rustc-dev` gives compiler facts after a save in an editor, with no manual step. The
/// check of the save passes without them. Then the server fetches the component from the dist, builds the fact collector,
/// and checks again. The component goes after the build. A failed fetch gives its reason in the log and to a request, and
/// the next save tries again. The `sr test` of the caller fetched nothing. Catches a save that a missing dist fails, a
/// request with no reason, a second manual step after the fetch, and 400 MB that stay in the store. Oracle: the place of
/// `one`, counted by hand, and the files of the store.
#[cfg(all(unix, feature = "toolchain"))]
fn one_save_gives_the_facts(scratch: &Path, project: &Path) {
    // The areas of the store with an entry of `rustc-dev`, or with a collector.
    let library = format!(
        "{}sr_facts{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    let made = || {
        let mut areas = vec!["components", "files", "drivers"];
        areas.retain(|area| {
            let entries = fs::read_dir(scratch.join("store/toolchains-v1").join(area));
            (entries.into_iter().flatten().flatten()).any(|entry| {
                entry.file_name().to_str().unwrap().contains("rustc-dev") || entry.path().join(&library).exists()
            })
        });
        areas
    };
    assert_eq!(made(), [""; 0]);
    let text = "pub fn one() -> u8 {\n    1\n}\n\npub fn two() -> u8 {\n    one() + one()\n}\n";
    fs::write(project.join("src/lib.rs"), text).unwrap();
    let date = pinned::channel().strip_prefix("nightly-").unwrap();
    let mut archives = fs::read_dir(scratch.join("dist").join(date))
        .unwrap()
        .map(|entry| entry.unwrap().path());
    let archive = archives
        .find(|path| path.display().to_string().contains("/rustc-dev-"))
        .unwrap();
    let away = scratch.join("away");
    fs::rename(&archive, &away).unwrap();
    let mut server = super::lsp::Server::of(installing(scratch, project, "lsp"));
    server.initialize("utf-8");
    let uri = super::lsp::uri_of(&project.join("src/lib.rs"));
    server.saves(&uri, text);
    let reason = server.pushed("window/logMessage").get("message").text().to_owned();
    let place = format!(r#"{{"textDocument":{{"uri":"{uri}"}},"position":{{"line":5,"character":5}}}}"#);
    let reply = server.reply("textDocument/definition", &place);
    assert!(
        reason.contains(&archive.display().to_string()) && reply.contains(reason.lines().next().unwrap()),
        "{reason}\n{reply}"
    );
    fs::rename(&away, &archive).unwrap();
    server.notify(
        "textDocument/didSave",
        &format!(r#"{{"textDocument":{{"uri":"{uri}"}}}}"#),
    );
    // The check and the fetch of each save, then the check that gives the facts.
    server.ended(5);
    let reply = server.reply("textDocument/definition", &place);
    let range = r#""range":{"start":{"line":0,"character":7},"end":{"line":0,"character":10}}"#;
    assert!(reply.contains(range), "{reply}");
    server.close();
    assert_eq!(made(), ["drivers"]);
}

/// Contract: each view of a toolchain that subrosa installs holds each component that the root
/// `[toolchain] components` names, beside each standard library of `[toolchain] std`. So a build script that reads the
/// source of the standard library from `RUSTUP_TOOLCHAIN` finds it, as the tests of rust-analyzer ask it. A build
/// script whose rustc finds no standard library of a target that the view lacks (E0463), as a nested `cargo build
/// --target` of wasmtime `test-programs-artifacts` does, fails with SR5009, whose help gives the line of `[toolchain]
/// std` with the target added to those that it names. A second host view would invalidate the first compiler's file stamps.
/// The distribution renames Clippy and supplies one host compiler with its target-independent sources.
#[cfg(unix)]
#[test]
fn a_view_holds_the_declared_parts_and_a_lacked_standard_library_names_its_key() {
    let scratch = scratch::Scratch::new("declared-parts").unwrap();
    let host = pinned_dist(&scratch.join("dist"), &[]);
    let pin = pinned::channel();
    let project = scratch.join("parts");
    fs::create_dir_all(project.join("src")).unwrap();
    let manifest = format!(
        "[package]\nname = \"parts\"\n\n[toolchain]\nchannel = \"{pin}\"\nstd = [\"{host}\"]\n\
         components = [\"clippy\", \"rust-src\"]\n"
    );
    fs::write(project.join("subrosa.toml"), manifest).unwrap();
    fs::write(project.join("src/lib.rs"), "").unwrap();
    let script = "fn main() {\n    let sysroot = std::path::PathBuf::from(std::env::var_os(\"RUSTUP_TOOLCHAIN\").unwrap());\n    \
                  assert!(sysroot.join(\"lib/rustlib/src/rust/library/core/src/lib.rs\").is_file());\n    \
                  let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                  let status = std::process::Command::new(std::env::var(\"RUSTC\").unwrap())\n        \
                  .args([\"--target\", \"wasm32-unknown-unknown\", \"--crate-type\", \"lib\", \"--emit\", \"metadata\"])\n        \
                  .args([\"--crate-name\", \"empty\", \"--out-dir\", &out, \"-\"])\n        \
                  .stdin(std::process::Stdio::null())\n        .status()\n        .unwrap();\n    \
                  assert!(status.success());\n}\n";
    fs::write(project.join("build.rs"), script).unwrap();
    let output = installing(&scratch, &project, "build").output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let diagnostics: Vec<Json> = records(&stdout, "diagnostic").into_iter().map(Json::parse).collect();
    // The note of the target comes after the end of each stream of the script.
    let said: Vec<_> = (diagnostics.iter())
        .filter(|diagnostic| diagnostic.get("code").text() == "SR5009")
        .map(|failed| (failed.get("notes").texts().last().copied(), failed.get("help").texts()))
        .collect();
    let note = "rustc found no standard library of `wasm32-unknown-unknown`, and the toolchain of the build holds none";
    let help =
        format!("set `std = [\"{host}\", \"wasm32-unknown-unknown\"]` in `[toolchain]` of the root `subrosa.toml`");
    assert_eq!(
        (output.status.code(), said),
        (Some(1), vec![(Some(note), vec![help.as_str()])]),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let views = fs::read_dir(scratch.join("store/toolchains-v1/sysroots")).unwrap();
    let compilers = views
        .map(|entry| entry.unwrap().path())
        .filter(|view| view.join("bin/rustc").is_file());
    let sources = compilers.map(|view| view.join("lib/rustlib/src/rust/library/core/src/lib.rs").is_file());
    assert_eq!(sources.collect::<Vec<_>>(), [true]);
    a_plan_acquires_only_its_targets_and_a_check_embeds_a_complete_module(&scratch, &host);
}

/// Contract: a request acquires the standard library of a target only when its plan has a crate for that target, and a
/// check gives a crate the complete file of an artifact entry. `[toolchain] targets` lists the target of `page`, but the
/// build of `native` needs only the host. The check of `app` acquires the other library, links the module of `page`, and
/// evaluates its first bytes. Catches a download of each listed target for each request, and a check that gives `app` no
/// file, or metadata in place of the module. Oracle: the names of the parts in the store, and the first 8 bytes of a
/// module in the WebAssembly specification.
#[cfg(unix)]
fn a_plan_acquires_only_its_targets_and_a_check_embeds_a_complete_module(scratch: &Path, host: &str) {
    let project = scratch.join("guests");
    let targets = format!("targets = [\"{host}\", \"{WASM}\"]\n");
    let entry = format!("page = {{ artifact = \"cdylib\", target = \"{WASM}\" }}");
    let app = format!("[package]\nname = \"app\"\n\n[deps]\n{entry}\n");
    let embeds = "const PAGE: &[u8] = include_bytes!(env!(\"CARGO_CDYLIB_FILE_PAGE\"));\n\
                  const _: () = assert!(matches!(PAGE, [0, b'a', b's', b'm', 1, 0, 0, 0, ..]));\n";
    for (file, text) in [
        (
            "subrosa.toml",
            super::manifest(&["native", "page", "app"], &targets).as_str(),
        ),
        ("native/subrosa.toml", "[package]\nname = \"native\"\n"),
        ("native/src/lib.rs", ""),
        (
            "page/subrosa.toml",
            "[package]\nname = \"page\"\n\n[crates.page]\nkind = \"cdylib\"\n",
        ),
        ("page/src/lib.rs", "#![feature(no_core)]\n#![no_core]\n"),
        ("app/subrosa.toml", &app),
        ("app/src/lib.rs", embeds),
    ] {
        fs::create_dir_all(project.join(file).parent().unwrap()).unwrap();
        fs::write(project.join(file), text).unwrap();
    }
    let run = |word: &str, package: &str| {
        let output = installing(scratch, &project, word)
            .args(["-p", package])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let parts = fs::read_dir(scratch.join("store/toolchains-v1/components")).unwrap();
        let names = parts.map(|part| part.unwrap().file_name().into_string().unwrap());
        names
            .filter(|name| name.contains(WASM) && !name.ends_with(".lock"))
            .count()
    };
    assert_eq!([run("build", "native"), run("check", "app")], [0, 1]);
}

/// The attributes of a crate of a guest, because the `core` of a guest is an empty file in the tests.
const BARE: &str = "#![feature(no_core)]\n#![no_core]\n";

/// The traits that a crate without `core` needs for a function with a parameter.
const SIZED: &str = "#[lang = \"pointee_sized\"]\npub trait PointeeSized {}\n\
                     #[lang = \"meta_sized\"]\npub trait MetaSized: PointeeSized {}\n\
                     #[lang = \"sized\"]\npub trait Sized: MetaSized {}\n";

/// Writes the member `page`, which needs `one` of the crate `word` in the library of its target. Its build script prints
/// whether `RUSTC` finds that.
fn page(scratch: &Scratch) {
    let probe = r##"fn main() {
    let var = |name| std::env::var(name).unwrap();
    let source = format!("{}/src/lib.rs", var("CARGO_MANIFEST_DIR"));
    let mut rustc = std::process::Command::new(var("RUSTC"));
    rustc.args(["--crate-type=lib", "--emit=metadata", "--target", &var("TARGET"), &source]);
    let status = rustc.current_dir(var("OUT_DIR")).output().unwrap().status;
    println!("cargo::warning=found={}", status.success());
}
"##;
    scratch.write("page/subrosa.toml", "[package]\nname = \"page\"\n");
    scratch.write(
        "page/src/lib.rs",
        &format!("{BARE}extern crate word;\npub use word::one;\n"),
    );
    scratch.write("page/build.rs", probe);
}

/// Compiles into `library` the crate `word` of `target`, which holds only the module `module`.
fn word(rustc: &Path, (module, target): (&str, &str), library: &Path) {
    let source = library.with_extension("rs");
    fs::write(&source, format!("{BARE}pub mod {module} {{}}\n")).unwrap();
    let mut rustc = Command::new(rustc);
    rustc.args(["--crate-name=word", "--crate-type=rlib", "--target", target]);
    assert!(rustc.arg(source).arg("-o").arg(library).status().unwrap().success());
}

/// Contract (first-use spec, "The toolchain on the machine"): with no machine key, a build takes the sysroot that rustup
/// installed for the release of `subrosa.lock`, on each host. It keeps that sysroot for a guest whose library rustup
/// lacks: the dist gives only that library, and a private view joins the two. So a build script that starts `RUSTC` finds
/// the library too, the next build needs no dist, and rustup keeps its files. With no dist, the build stops with SR2003.
/// Catches a form that only one host has and the fixture of the query test does not show, such as the `rustc.exe` and
/// the home of rustup of Windows. Catches a sysroot that the discovery accepts and the build cannot use, a second
/// complete toolchain, and a view whose `rustc` takes the sysroot of rustup. Oracle: the layout
/// `<home>/toolchains/<name>-<host>` of rustup, `rustc -vV` of the pinned toolchain, which rustup installed on each host
/// of the tests, a dist that offers one component, and rustc, which refuses a crate whose library is absent.
#[test]
fn a_build_takes_the_rustup_sysroot_of_the_locked_release() {
    let scratch = Scratch::new("rustup-sysroot");
    let pin = pinned::channel();
    let sysroot = Path::new(pinned::sysroot());
    // CI, the remote lanes, and the Mac install the pin through rustup. Another install is a fault of the host.
    let toolchains = sysroot
        .parent()
        .filter(|dir| dir.file_name() == Some("toolchains".as_ref()));
    assert!(
        toolchains.is_some() && sysroot.join("lib/rustlib/multirust-channel-manifest.toml").is_file(),
        "the pinned toolchain at {} is no install of rustup: run `rustup toolchain install`",
        sysroot.display()
    );
    let home = toolchains.and_then(Path::parent).unwrap();
    let rustc = sysroot
        .join("bin")
        .join(format!("rustc{}", std::env::consts::EXE_SUFFIX));
    let verbose = String::from_utf8(Command::new(&rustc).arg("-vV").output().unwrap().stdout).unwrap();
    let field = |name: &str| {
        (verbose.lines())
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
            .unwrap()
    };
    // The dist offers one component. The installed targets differ on each host.
    let guest = [
        "wasm32v1-none",
        "thumbv6m-none-eabi",
        "thumbv7m-none-eabi",
        "riscv32e-unknown-none-elf",
    ]
    .into_iter()
    .find(|guest| !sysroot.join("lib/rustlib").join(guest).try_exists().unwrap())
    .expect("the test needs a guest without an installed standard library");
    let date = pin.strip_prefix("nightly-").unwrap();
    let offered = scratch.0.parent().unwrap().join("dist");
    let dist = offered.join(date);
    let library = dist.join("top/rust-std/lib/rustlib").join(guest).join("lib");
    fs::create_dir_all(&library).unwrap();
    fs::write(library.join("libcore-none.rlib"), "").unwrap();
    word(&rustc, ("one", guest), &library.join("libword.rlib"));
    let mut tar = Command::new("tar");
    tar.args(["-czf", "std.tar.gz", "top"]).env("COPYFILE_DISABLE", "1");
    assert!(tar.current_dir(&dist).status().unwrap().success());
    let sha = |bytes: &[u8]| subrosa::digest::Sha256::of(bytes).hex().digits(64).to_owned();
    let manifest = format!(
        "date = \"{date}\"\n[pkg.rustc]\nversion = \"{}\"\ngit_commit_hash = \"{}\"\n[pkg.rust-std.target.{guest}]\n\
         available = true\nurl = \"https://static.rust-lang.org/dist/{date}/std.tar.gz\"\nhash = \"{}\"\n",
        field("release"),
        field("commit-hash"),
        sha(&fs::read(dist.join("std.tar.gz")).unwrap())
    );
    fs::write(dist.join("channel-rust-nightly.toml"), &manifest).unwrap();
    let named = format!("{}  channel-rust-nightly.toml\n", sha(manifest.as_bytes()));
    fs::write(dist.join("channel-rust-nightly.toml.sha256"), named).unwrap();
    scratch.root(&["util", "app", "page"], "");
    page(&scratch);
    // An empty machine key `toolchains.<pin>` names no sysroot, and the keys of the scratch name no dist.
    let unset = format!("toolchains.{pin}=");
    let dist = format!("dist={}", offered.display());
    let sr = |args: &[&str]| {
        let mut command = scratch.command(&[&["--set", &unset][..], args].concat());
        command.env("RUSTUP_HOME", home).output().unwrap()
    };
    assert_eq!(sr(&["--set", &dist, "lock"]).status.code(), Some(0));
    let build = |options: &[&str], package: &[&str], (code, said, counts): (i32, &str, &str)| {
        let built = sr(&[options, &["build", "--locked", "-p"], package].concat());
        let stderr = String::from_utf8_lossy(&built.stderr);
        assert_eq!(built.status.code(), Some(code), "{options:?} {package:?}: {stderr}");
        assert!(
            stderr.contains(said) && summary(&built).contains(counts),
            "{options:?} {package:?}: {stderr}"
        );
    };
    let of_guest = ["page", "--target", guest];
    build(&["--offline"], &["app"], (0, "", "2 compiled, 0 reused"));
    build(&["--offline"], &of_guest, (1, "error[SR2003]", ""));
    build(&["--set", &dist], &of_guest, (0, "found=true", "3 compiled, 0 reused"));
    fs::remove_dir_all(&offered).unwrap();
    build(
        &["--offline", "--set", &dist],
        &of_guest,
        (0, "found=true", "0 compiled, 3 reused"),
    );
    let parts = fs::read_dir(scratch.0.join("store/toolchains-v1/components")).unwrap();
    let parts = parts.map(|part| part.unwrap().file_name().into_string().unwrap());
    let parts: Vec<_> = parts.filter(|part| !part.ends_with(".lock")).collect();
    assert!(matches!(&parts[..], [part] if part.contains(guest)), "{parts:?}");
    assert!(!sysroot.join("lib/rustlib").join(guest).exists());
    let found =
        Json::parse(&String::from_utf8(sr(&["--format", "json", "--offline", "query", "toolchain"]).stdout).unwrap());
    let found = ["origin", "name", "sysroot"].map(|key| found.get(key).text().to_owned());
    assert_eq!(found, ["local", pin, pinned::sysroot()]);
}

/// Contract: a compile depends on each file of the library of its target in a sysroot that `sr` did not install. With no
/// channel manifest, it depends on the libraries of the compiler too. So the next build compiles with a changed file, and
/// takes its earlier result when the earlier bytes come back. The run of a build script depends on the library of its
/// target, which a probe can read. `x.py build` writes a sysroot again in place and often keeps `rustc`. A repair of a
/// sysroot of rustup keeps `rustc` and the manifest. rustup can add `rustc-dev` and `llvm-tools` later. They put files
/// beside the library of the host that no compile reads, so nothing compiles again. Catches a key with no library: the
/// build then passes with a crate of the old library, and a script keeps its old answer. Catches also a key with a file
/// of another component. Oracle: rustc, which refuses the crate and the probe when the library has no item `one`, the
/// three units of the package (its script, the run of the script, and its library), and the file lists of rustup.
#[test]
fn a_build_sees_a_changed_library_of_a_sysroot_that_it_did_not_install() {
    let scratch = Scratch::new("borrowed-library");
    let dir = scratch.0.parent().unwrap();
    let (linked, guest) = (dir.join("linked"), "wasm32-unknown-unknown");
    let host = super::support::linked(&linked, pinned::sysroot(), &[guest]);
    for module in ["one", "two"] {
        word(&linked.join("bin").join("rustc"), (module, guest), &dir.join(module));
    }
    scratch.root(&["page"], "");
    page(&scratch);
    let library = |target: &str| linked.join(format!("lib/rustlib/{target}/lib/libword.rlib"));
    let key = format!("toolchains.{}={}", pinned::channel(), linked.display());
    let build = || scratch.sr(&["--set", &key, "build", "--target", guest]);
    for manifest in [false, true] {
        if manifest {
            let file = "lib/rustlib/multirust-channel-manifest.toml";
            fs::copy(Path::new(pinned::sysroot()).join(file), linked.join(file)).unwrap();
        }
        for (word, code, reused) in [("one", 0, false), ("two", 1, false), ("one", 0, true)] {
            fs::copy(dir.join(word), library(guest)).unwrap();
            let built = build();
            let found = String::from_utf8_lossy(&built.stderr).contains(&format!("found={}", word == "one"));
            let kept = summary(&built) == "profile=dev · 0 compiled, 3 reused\n";
            assert_eq!(
                (built.status.code(), found, kept),
                (Some(code), true, reused),
                "{manifest} {word}"
            );
        }
        // The library of the host is in the build script. The channel manifest vouches for the compiler.
        let driver = linked
            .join(if cfg!(windows) { "bin" } else { "lib" })
            .join("librustc_driver-word.so");
        for file in [library(&host), driver].into_iter().take(if manifest { 1 } else { 2 }) {
            fs::write(file, manifest.to_string()).unwrap();
            assert_eq!(summary(&build()), "profile=dev · 3 compiled, 0 reused\n", "{manifest}");
        }
    }
    for (component, file) in [
        ("rustc-dev", "librustc_span-0.rmeta"),
        ("llvm-tools-preview", "libLLVM.so.0"),
    ] {
        let file = format!("lib/rustlib/{host}/lib/{file}");
        fs::write(linked.join(&file), component).unwrap();
        let manifest = linked.join(format!("lib/rustlib/manifest-{component}-{host}"));
        fs::write(manifest, format!("file:{file}\n")).unwrap();
        assert_eq!(summary(&build()), "profile=dev · 0 compiled, 3 reused\n", "{component}");
    }
}

/// Contract: for a target whose library the toolchain lacks and Rust does not publish, the build makes `core` and
/// `alloc` from the sources in the toolchain, one time. Another profile and another checkout take that library. A
/// changed source or `rustc` gives a new library, and each program compiles again. No build writes into the toolchain.
/// An archive names its sources as an archive of Rust does. The library for BPF has complete debug information, from
/// which a kernel gets the types of a program. The error of a crate that needs `std` names the crate and the target.
/// Catches a library for each profile or checkout, a program that keeps the library of old sources or of another
/// compiler, files left in the toolchain, an archive with a directory of its user, and a BPF program that a kernel
/// refuses for its types. Oracle: rustc, which refuses `page` when `alloc` has no item `one` and names the type of a
/// parameter only in complete debug information, the archives of `alloc` in the store, and the files of the toolchain.
#[test]
fn a_build_makes_the_library_that_rust_does_not_publish() {
    let scratch = Scratch::new("library-source");
    let dir = scratch.0.parent().unwrap();
    let (linked, guest, bpf) = (dir.join("linked"), "riscv32e-unknown-none-elf", "bpfel-unknown-none");
    // The names of the guests are bytes of `rustc`, so another list gives another `rustc`.
    let install = |guests: &[&str]| {
        super::support::linked(&linked, pinned::sysroot(), guests);
        for guest in guests {
            fs::remove_dir_all(linked.join("lib/rustlib").join(guest)).unwrap();
        }
    };
    install(&[guest]);
    let alloc = linked.join("lib/rustlib/src/rust/library/alloc");
    fs::create_dir_all(alloc.join("src")).unwrap();
    let features = "[features]\ncompiler-builtins-mem = []\ncompiler-builtins-c = [\"absent/c\"]\n";
    let manifest = format!("[package]\nname = \"alloc\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n{features}");
    fs::write(alloc.join("Cargo.toml"), manifest).unwrap();
    let library = |module: &str| {
        let stable = "stable(feature = \"fixture\", since = \"1.0.0\")";
        let text = format!(
            "#![feature(no_core, lang_items, staged_api)]\n#![no_core]\n#![{stable}]\n#[{stable}]\n\
             pub mod {module} {{}}\nmod typed {{\n{SIZED}#[unsafe(no_mangle)]\n\
             extern \"C\" fn read(_: *const u32) {{}}\n}}\n"
        );
        fs::write(alloc.join("src/lib.rs"), text).unwrap();
    };
    library("one");
    let toolchain = super::basics::tree(&linked);
    let second = dir.join("second");
    for root in [&scratch.0, &second] {
        for (file, text) in [
            ("subrosa.toml", super::manifest(&["page", "rich"], "")),
            ("page/subrosa.toml", "[package]\nname = \"page\"\n".to_owned()),
            (
                "page/src/lib.rs",
                format!("{BARE}extern crate alloc;\npub use alloc::one;\n"),
            ),
            ("rich/subrosa.toml", "[package]\nname = \"rich\"\n".to_owned()),
            ("rich/src/lib.rs", String::new()),
        ] {
            fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            fs::write(root.join(file), text).unwrap();
        }
    }
    let key = format!("toolchains.{}={}", pinned::channel(), linked.display());
    let build = |root: &Path, package: &[&str]| {
        let args = [&["--set", &key, "build", "--target", guest, "-p"], package].concat();
        scratch.command(&args).current_dir(root).output().unwrap()
    };
    let made = || {
        let outputs = fs::read_dir(scratch.0.join("store/out")).unwrap().flatten();
        let files = outputs.flat_map(|output| fs::read_dir(output.path()).unwrap().flatten());
        let archive = |name: &str| name.starts_with("liballoc-") && name.ends_with(".rlib");
        let archives = files.filter(|file| archive(file.file_name().to_str().unwrap()));
        archives.map(|file| file.path()).collect::<Vec<_>>()
    };
    let archives = || made().len();
    let runs: [(&Path, &[&str], &str, usize); 4] = [
        (&scratch.0, &["page"], "profile=dev · 1 compiled, 0 reused\n", 1),
        (
            &scratch.0,
            &["page", "--release"],
            "profile=release · 1 compiled, 0 reused\n",
            1,
        ),
        (&second, &["page"], "profile=dev · 0 compiled, 1 reused\n", 1),
        (&scratch.0, &["page"], "profile=dev · 0 compiled, 1 reused\n", 1),
    ];
    for (root, package, counts, made) in runs {
        let built = build(root, package);
        let stderr = String::from_utf8_lossy(&built.stderr);
        assert_eq!((&*summary(&built), archives()), (counts, made), "{package:?}: {stderr}");
    }
    let holding = |text: &str| {
        let archives = made().into_iter().map(|path| fs::read(path).unwrap());
        archives
            .filter(|archive| archive.windows(text.len()).any(|bytes| bytes == text.as_bytes()))
            .count()
    };
    let source = ["/library", "alloc", "src", "lib.rs"].join(std::path::MAIN_SEPARATOR_STR);
    assert_eq!((holding(&source), holding("library-source")), (1, 0));
    let refused = build(&scratch.0, &["rich"]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    let note =
        format!("`rich` needs `std`, and the library of the toolchain for `{guest}` holds `core` and `alloc` only");
    assert!(refused.status.code() == Some(1) && stderr.contains(&note), "{stderr}");
    assert_eq!(super::basics::tree(&linked), toolchain);
    for (module, code) in [("two", 1), ("one", 0)] {
        library(module);
        let built = build(&scratch.0, &["page"]);
        let stderr = String::from_utf8_lossy(&built.stderr);
        assert_eq!((built.status.code(), archives()), (Some(code), 2), "{module}: {stderr}");
    }
    fs::remove_dir_all(linked.join("bin")).unwrap();
    install(&[guest, bpf]);
    let built = build(&scratch.0, &["page"]);
    let stderr = String::from_utf8_lossy(&built.stderr);
    let compiled = "profile=dev · 1 compiled, 0 reused\n";
    assert_eq!((&*summary(&built), archives()), (compiled, 3), "{stderr}");
    let built = scratch.sr(&["--set", &key, "build", "--target", bpf, "-p", "page"]);
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert_eq!((&*summary(&built), holding("*const u32")), (compiled, 1), "{stderr}");
}

/// A program that a host program embeds holds the code of its entry point. With no entry point, the linker of a chip keeps
/// no code and still passes. The build then fails, names the program and its target, and places nothing. A lock domain can
/// name the target and the profile of the program, and a build of it writes the file below these names. Catches a pass
/// with firmware that never starts, a check that reads only the files in `target/`, where no embedded program is, and
/// firmware in `target/debug`, where a program of the host has its place. Oracle: `bx lr` of the Arm architecture,
/// `0x4770`, is the only instruction of an empty function.
#[test]
fn a_program_with_nothing_to_load_stops_the_build() {
    let scratch = Scratch::new("empty-program");
    let (linked, chip) = (scratch.0.parent().unwrap().join("linked"), "thumbv6m-none-eabi");
    super::support::linked(&linked, pinned::sysroot(), &[chip]);
    let embed =
        format!("[package]\nname = \"flasher\"\n\n[deps]\nfirm = {{ artifact = \"bin\", target = \"{chip}\" }}\n");
    scratch.root(&["firm", "flasher"], "");
    scratch.write("firm/subrosa.toml", "[package]\nname = \"firm\"\n");
    let firm = format!(
        "#![feature(no_core, lang_items)]\n#![no_core]\n#![no_main]\n{SIZED}\
         #[unsafe(no_mangle)]\npub extern \"C\" fn boot() {{}}\n"
    );
    scratch.write("firm/src/main.rs", &firm);
    scratch.write("flasher/subrosa.toml", &embed);
    let program = "const FIRM: &[u8] = include_bytes!(env!(\"CARGO_BIN_FILE_FIRM_firm\"));\n\
                   fn main() {\n    println!(\"{}\", FIRM.windows(2).any(|code| code == [0x70, 0x47]));\n}\n";
    scratch.write("flasher/src/main.rs", program);
    let key = format!("toolchains.{}={}", pinned::channel(), linked.display());
    let run = || scratch.sr(&["--set", &key, "run", "-p", "flasher"]);
    let refused = run();
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(
        (refused.status.code(), &*refused.stdout),
        (Some(1), &b""[..]),
        "{stderr}"
    );
    let error = format!("error[SR4031]: the program `firm` has nothing to load on `{chip}`\n");
    assert!(stderr.contains(&error), "{stderr}");
    let entry = "fn main() {\n    println!(\"cargo::rustc-link-arg-bins=--entry=boot\");\n}\n";
    scratch.write("firm/build.rs", entry);
    let passed = run();
    assert_eq!(
        (passed.status.code(), &*passed.stdout),
        (Some(0), &b"true\n"[..]),
        "{passed:?}"
    );
    let domain = format!("[domains.chip]\nmembers = [\"firm\"]\ntarget = \"{chip}\"\nprofile = \"release\"\n");
    scratch.root(&["firm", "flasher"], &domain);
    let built = scratch.sr(&["--set", &key, "build", "-p", "firm"]);
    assert_eq!(built.status.code(), Some(0), "{built:?}");
    let placed = |dir: &str| scratch.0.join("target").join(dir).join("firm").exists();
    assert_eq!([placed(&format!("{chip}/release")), placed("debug")], [true, false]);
}

/// A glibc floor must exist for the requested architecture. A bad floor used to reach compiler discovery
/// as part of the triple and could start a download before the failure.
#[test]
fn invalid_glibc_floors_stop_before_acquisition() {
    let scratch = Scratch::new("bad-floor");
    scratch.write(
        "subrosa.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    scratch.write("src/main.rs", "fn main() {}\n");
    for target in [
        "aarch64-unknown-linux-gnu.2.16",
        "x86_64-unknown-linux-gnu.2.45",
        "aarch64-unknown-linux-gnu.2.17.1",
        "riscv64gc-unknown-linux-gnu.2.17",
    ] {
        let failed = scratch.sr(&["build", "--offline", "--target", target]);
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert!(
            stderr.starts_with(&format!("error[SR4031]: unsupported glibc baseline in `{target}`\n")),
            "{stderr}"
        );
        assert!(!scratch.0.join("subrosa.lock").exists());
    }
}

/// A preview leaves the lock absent. The following build must still publish it and run the build script.
#[test]
fn preview_does_not_publish_or_execute_the_project() {
    let scratch = Scratch::new("plan-lock");
    scratch.write(
        "subrosa.toml",
        &format!("[package]\nname='app'\n[toolchain]\nchannel='{}'\n", pinned::channel()),
    );
    scratch.write("src/main.rs", r#"fn main() { println!("{}", env!("GREETING")); }"#);
    scratch.write(
        "build.rs",
        "fn main() { println!(\"cargo:rustc-env=GREETING=ready\"); }\n",
    );
    let lock = scratch.0.join("subrosa.lock");
    let preview = scratch.sr(&["build", "--plan"]);
    assert_eq!(
        preview.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    assert!(!lock.exists());
    let exe = scratch
        .0
        .join(format!("target/debug/app{}", std::env::consts::EXE_SUFFIX));
    assert!(!exe.exists());
    let build = scratch.sr(&["build"]);
    assert_eq!(
        build.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    assert!(fs::read_to_string(lock).unwrap().contains("[member.app]"));
    assert_eq!(Command::new(exe).output().unwrap().stdout, b"ready\n");
}

/// A JNI link needs the Android NDK. A preview must identify the missing SDK before it writes the lock.
/// A metadata check needs no linker.
#[test]
fn a_link_preview_reports_the_missing_sdk() {
    let scratch = Scratch::new("plan-sdk");
    scratch.write("src/lib.rs", include_str!("../fixtures/portable-android/src/lib.rs"));
    scratch.write(
        "subrosa.toml",
        &format!(
            "{}\n[toolchain]\nchannel='{}'\n",
            include_str!("../fixtures/portable-android/subrosa.toml"),
            pinned::channel()
        ),
    );
    let linked = scratch.0.parent().unwrap().join("linked");
    super::support::linked(&linked, pinned::sysroot(), &["aarch64-linux-android"]);
    let key = format!("toolchains.{}={}", pinned::channel(), linked.display());
    let preview = |verb| {
        scratch
            .command(&[
                "--set",
                &key,
                verb,
                "--offline",
                "--plan",
                "--target",
                "aarch64-linux-android",
                "--format",
                "json",
            ])
            .env_remove("ANDROID_NDK_HOME")
            .output()
            .unwrap()
    };
    let link = preview("build");
    assert_eq!(link.status.code(), Some(1), "{link:?}");
    let error = String::from_utf8(link.stdout).unwrap();
    assert!(
        error.contains(r#""code":"SR4031""#) && error.contains("ANDROID_NDK_HOME"),
        "{error}"
    );
    let check = preview("check");
    assert_eq!(check.status.code(), Some(0), "{check:?}");
    assert!(!scratch.0.join("subrosa.lock").exists());
}

/// Contract: a check links nothing for its target, so it needs no SDK, also when the crate embeds a program for another
/// target. Catches the link of that program taken for a link of the request: SR4031 asked for the Android NDK, and a
/// portable Linux target made its libraries with a compiler that lacks the target. Oracle: only `tool` links, for the
/// host.
#[test]
fn a_check_with_an_embedded_program_needs_no_sdk() {
    let scratch = Scratch::new("check-sdk");
    let linked = scratch.0.parent().unwrap().join("linked");
    let host = super::support::linked(&linked, pinned::sysroot(), &["aarch64-linux-android"]);
    scratch.root(&["page", "tool"], "");
    let entry = format!("tool = {{ artifact = \"bin\", target = \"{host}\" }}");
    scratch.write(
        "page/subrosa.toml",
        &format!("[package]\nname = \"page\"\n\n[deps]\n{entry}\n"),
    );
    scratch.write("page/src/lib.rs", BARE);
    scratch.write("tool/subrosa.toml", "[package]\nname = \"tool\"\n");
    scratch.write("tool/src/main.rs", "fn main() {}\n");
    let key = format!("toolchains.{}={}", pinned::channel(), linked.display());
    let check = [
        "--set",
        &key,
        "check",
        "-p",
        "page",
        "--target",
        "aarch64-linux-android",
    ];
    let checked = scratch.command(&check).env_remove("ANDROID_NDK_HOME").output().unwrap();
    let stderr = String::from_utf8_lossy(&checked.stderr);
    assert_eq!(checked.status.code(), Some(0), "{stderr}");
}

/// Each Linux lane links both deployment floors with its own Rust distribution. A restored executable must
/// still start on the host, run its constructors and read file metadata through the selected libc ABI.
#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn glibc_floors_keep_independent_runnable_outputs() {
    let scratch = Scratch::new("glibc");
    let arch = std::env::consts::ARCH;
    let first = format!("{arch}-unknown-linux-gnu.2.17");
    let last = format!("{arch}-unknown-linux-gnu.2.44");
    scratch.write("src/main.rs", include_str!("../fixtures/portable/src/main.rs"));
    scratch.write(
        "subrosa.toml",
        &format!(
            "default-target = '{first}'\n{}\n[toolchain]\ntargets = ['{first}', '{last}']\nchannel = '{}'\n",
            include_str!("../fixtures/portable/subrosa.toml"),
            pinned::channel()
        ),
    );
    let build = |args: &[&str]| {
        let result = scratch.sr(args);
        assert_eq!(
            result.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    let program = |target: &str| scratch.0.join("target").join(target).join("release/portable");
    build(&["build", "-r", "--offline"]);
    let bytes = fs::read(program(&first)).unwrap();
    fs::remove_dir_all(scratch.0.join("target")).unwrap();
    build(&["build", "-r", "--locked", "--offline"]);
    build(&["build", "-r", "--locked", "--offline", "--target", &last]);
    assert_eq!(fs::read(program(&first)).unwrap(), bytes);
    for target in [&first, &last] {
        let run = Command::new(program(target)).output().unwrap();
        assert_eq!(run.status.code(), Some(0), "{}", String::from_utf8_lossy(&run.stderr));
        assert_eq!(run.stdout, format!("linux {arch}\n").as_bytes());
    }
}

/// Contract: a lock domain can name its compiler, and one build then takes the program of that domain as a file. Each
/// program holds the standard library of its own compiler, and a library that the domain names by its path compiles for
/// each of the two. An edit of one side compiles nothing of the other one. A command that needs no file of the domain
/// takes no compiler for it. A library across the two compilers stops the plan.
/// Catches one compiler for both sides, a result of one compiler that serves the other one, a compile of a side that did
/// not change, a second compiler for a command that needs none, and E0514 in place of the refusal.
/// Oracle: the commit of each `rustc -vV`, which the paths of each standard library name, and the actions by hand.
#[test]
fn a_lock_domain_builds_its_program_with_its_own_compiler() {
    let (release, old) = super::old_rustc();
    let scratch = Scratch::new("two-compilers");
    let domain = format!("\n[domains.gen]\nroot = \"gen\"\nmembers = [\"gen\"]\ntoolchain = \"{release}\"\n");
    scratch.root(&["util", "app", "gen"], &domain);
    let util = "[package]\nname = \"util\"\nedition = \"2021\"\n";
    scratch.write("util/subrosa.toml", util);
    // A path to a package of another workspace reads its `Cargo.toml`.
    scratch.write("util/Cargo.toml", util);
    let linked = |util: &str| {
        let manifest = format!("[package]\nname = \"gen\"\nedition = \"2021\"\n\n[deps]\nutil = {util}\n");
        scratch.write("gen/subrosa.toml", &manifest);
    };
    linked("{ path = \"../util\" }");
    let generator = "fn main() {\n    println!(\"{} from gen\", util::greet());\n}\n";
    scratch.write("gen/src/main.rs", generator);
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nutil = true\n\n[build-deps]\ngen = { artifact = \"bin\" }\n",
    );
    scratch.write(
        "app/build.rs",
        "fn main() {\n    let file = std::env::var(\"CARGO_BIN_FILE_GEN\").unwrap();\n    \
         let ran = std::process::Command::new(&file).output().unwrap();\n    \
         println!(\"cargo::rustc-env=WORD={}\", String::from_utf8(ran.stdout).unwrap().trim());\n    \
         println!(\"cargo::rustc-env=FILE={file}\");\n}\n",
    );
    let program = "fn main() {\n    println!(\"{} {}\", util::greet(), env!(\"WORD\"));\n    \
                   println!(\"{}\", env!(\"FILE\"));\n}\n";
    scratch.write("app/src/main.rs", program);
    let key = format!("toolchains.{release}={old}");
    // The crate of each start, then the lines of the program.
    let build = || {
        let output = scratch.sr(&["--set", &key, "--format", "json", "build", "-p", "app"]);
        assert_eq!(output.status.code(), Some(0));
        let ran = Command::new(app(&scratch)).output().unwrap();
        let lines = String::from_utf8(ran.stdout).unwrap();
        let lines: Vec<String> = lines.lines().map(str::to_owned).collect();
        (super::compiled(&String::from_utf8(output.stdout).unwrap()), lines)
    };
    let failed = |args: &[&str]| {
        let output = scratch.sr(args);
        (output.status.code(), String::from_utf8(output.stderr).unwrap())
    };
    let script = "build-script-build";
    let (starts, lines) = build();
    assert_eq!(starts, ["app", script, script, "gen", "util", "util"]);
    assert_eq!(lines[0], "hi hi from gen");
    let commits = [pinned::sysroot(), &old].map(|sysroot| {
        let rustc = Path::new(sysroot)
            .join("bin")
            .join(format!("rustc{}", std::env::consts::EXE_SUFFIX));
        let verbose = String::from_utf8(Command::new(rustc).arg("-vV").output().unwrap().stdout).unwrap();
        let commit = verbose.lines().find_map(|line| line.strip_prefix("commit-hash: "));
        format!("/rustc/{}", commit.unwrap())
    });
    let holds = |file: &Path| {
        let bytes = fs::read(file).unwrap();
        (commits.each_ref()).map(|commit| bytes.windows(commit.len()).any(|at| at == commit.as_bytes()))
    };
    assert_eq!(
        (holds(&app(&scratch)), holds(Path::new(&lines[1]))),
        ([true, false], [false, true])
    );

    scratch.write("app/src/main.rs", &program.replace("{} {}", "{}, {}"));
    let (starts, lines) = build();
    assert_eq!((starts, &*lines[0]), (vec!["app".to_owned()], "hi, hi from gen"));
    scratch.write("gen/src/main.rs", &generator.replace("from", "of"));
    let (starts, lines) = build();
    assert_eq!(starts, ["app", script, "gen"]);
    assert_eq!(lines[0], "hi, hi of gen");

    // The stable release takes no sanitizer, and its program is only for the build script, which takes none.
    assert_eq!(
        failed(&["--set", &key, "build", "--sanitize", "address", "--plan", "-p", "app"]).0,
        Some(0)
    );

    // No key names the compiler of the domain now.
    assert_eq!(failed(&["test", "-p", "util"]).0, Some(0));
    let (code, stderr) = failed(&["build"]);
    assert!(
        code == Some(1) && stderr.contains("error[SR2001]") && stderr.contains(release),
        "{stderr}"
    );
    linked("true");
    let (code, stderr) = failed(&["--set", &key, "build"]);
    let refusal = "error[SR4033]: `gen` links `util`, which another compiler builds\n";
    assert!(code == Some(1) && stderr.contains(refusal), "{stderr}");
}

/// Contract: a static library is a file, so it crosses two compilers. A Rust program that links it holds two standard
/// libraries. The linkers of Linux and Windows refuse that, and the error names the library and the kinds that link apart. The
/// linker of macOS takes it.
/// Catches a linker error with no cause, and a plan that refuses a library that a linker takes.
/// Oracle: the linker of each host, and the value of `seven`.
#[test]
fn a_link_that_holds_two_standard_libraries_names_the_library_of_the_other_compiler() {
    let (release, old) = super::old_rustc();
    let scratch = Scratch::new("two-standard-libraries");
    let domain = format!("\n[domains.gen]\nmembers = [\"gen\"]\ntoolchain = \"{release}\"\n");
    scratch.root(&["app", "gen"], &domain);
    let library = "[package]\nname = \"gen\"\nedition = \"2021\"\n\n[crates.gen]\nkind = \"staticlib\"\n";
    scratch.write("gen/subrosa.toml", library);
    let seven = "#[no_mangle]\npub extern \"C\" fn seven() -> usize {\n    std::env::args().take(0).count() + 7\n}\n";
    scratch.write("gen/src/lib.rs", seven);
    let app = "[package]\nname = \"app\"\n\n[build-deps]\ngen = { artifact = \"staticlib\" }\n";
    scratch.write("app/subrosa.toml", app);
    scratch.write(
        "app/build.rs",
        "fn main() {\n    let file = std::env::var(\"CARGO_STATICLIB_FILE_GEN\").unwrap();\n    \
         let dir = std::path::Path::new(&file).parent().unwrap();\n    \
         println!(\"cargo::rustc-link-search=native={}\", dir.display());\n    \
         println!(\"cargo::rustc-link-lib=static=gen\");\n}\n",
    );
    let program =
        "unsafe extern \"C\" {\n    safe fn seven() -> usize;\n}\n\nfn main() {\n    println!(\"{}\", seven());\n}\n";
    scratch.write("app/src/main.rs", program);
    let output = scratch.sr(&["--set", &format!("toolchains.{release}={old}"), "build", "-p", "app"]);
    if cfg!(target_os = "macos") {
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(Command::new(self::app(&scratch)).output().unwrap().stdout, b"7\n");
    } else {
        let stderr = String::from_utf8(output.stderr).unwrap();
        let note = "`app` links the static library `gen`, which another compiler builds";
        assert!(output.status.code() == Some(1) && stderr.contains(note), "{stderr}");
    }
}

/// Whether `store` holds the result of an action that made a file whose name starts with `name`.
fn recorded(store: &Path, name: &str) -> bool {
    (fs::read_dir(store).into_iter().flatten().flatten())
        .filter(|area| area.file_name().to_string_lossy().starts_with("results-v"))
        .flat_map(|area| fs::read_dir(area.path()).into_iter().flatten().flatten())
        .filter_map(|record| fs::read(record.path()).ok())
        .any(|bytes| bytes.windows(name.len()).any(|at| at == name.as_bytes()))
}

/// Contract: the root pins a custom toolchain, by its release and by an archive for each host, and a lock domain
/// selects it. A build of the program of the domain gets the archive of this host, and compiles the program with it. A
/// third-party crate of the application compiles while the archive downloads, and the summary of the build counts it
/// one time, also when the application fails. An unchanged build, an edit of the application, another profile of the
/// command, and a second checkout get and compile nothing of the domain, which names its own profile. `sr lock`, an
/// update, and a command that needs no file of the domain get nothing, also on a host with no archive. There, a build
/// of the program is SR2001 before a compile. An archive with another SHA-256 or another release than the manifest is
/// SR2004. The target set of the project does not bound the domain. An archive can have no Clippy, and a check of the
/// program then takes the lints of `rustc` alone. A sanitizer of the command does not reach the program. A `[target]`
/// entry selects the toolchain for its target with no domain. The list of the toolchains names it, and the removal of
/// unused ones keeps it. Catches a download for a command that needs none, a compile of a third-party crate that waits
/// for the archive or that the summary counts as reused too, a result that only one checkout or one profile can take,
/// an archive that the manifest does not name, a compile before a refusal, SR4005 for the target of a guest, a list
/// that fails on an archive with the files of rustup, and a request to the dist for a channel with the name of the
/// toolchain. Also catches SR2005 and SR2008 for a toolchain that has no Clippy and takes no sanitizer. Oracle: the
/// release and the commit in the `rustc -vV` of the packed toolchain, the SHA-256 of the archive, the log of the
/// origin, which holds the archive until the store has the result of the crate, and the actions by hand.
#[test]
fn a_lock_domain_gets_its_custom_toolchain_from_the_archive_of_the_host() {
    let (release, old) = super::old_rustc();
    let field = |sysroot: &str, name: &str| {
        let verbose = Command::new(Path::new(sysroot).join("bin/rustc")).arg("-vV").output();
        let verbose = String::from_utf8(verbose.unwrap().stdout).unwrap();
        let value = verbose.lines().find_map(|line| line.strip_prefix(name));
        value.unwrap().to_owned()
    };
    let host = field(&old, "host: ");
    let scratch = Scratch::new("custom-toolchain");
    let beside = scratch.0.parent().unwrap().to_path_buf();
    let archive = beside.join("vendor.tar.gz");
    // As that of a vendor, the archive has no Clippy. The build uses no Cargo and no tool of LLVM.
    let tools = format!("--exclude=./lib/rustlib/{host}/bin");
    let mut tar = Command::new("tar")
        .args(["-C", &old, "--exclude=*clippy*", "--exclude=*cargo*", &tools])
        .args(["-cf", "-", "./bin", "./lib"])
        .env("COPYFILE_DISABLE", "1")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let hash = stored(tar.stdout.take().unwrap(), &archive).hex().digits(64).to_owned();
    assert!(tar.wait().unwrap().success());
    // The archive goes out only after the store holds the result of `leaf`. After two minutes with none, no archive does.
    let results = scratch.0.join("store");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let (url, log) = origin::origin(move |_| {
        while !recorded(&results, "libleaf-") {
            if std::time::Instant::now() > deadline {
                return (504, Vec::new(), Vec::new());
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        (200, Vec::new(), fs::read(&archive).unwrap())
    });
    let domain = "[domains.guest]\nmembers = [\"guest\"]\ntoolchain = \"nightly-vm\"\nprofile = \"release\"\n";
    let root = |(release, target, sha256): (&str, &str, &str), selection: &str| {
        let own = format!(
            "targets = [\"{host}\"]\n\n[toolchains.nightly-vm]\nrelease = \"{release}\"\n\n\
             [toolchains.nightly-vm.archives.{target}]\nurl = \"{url}/{target}.tar.gz\"\nsha256 = \"{sha256}\"\n\n\
             {selection}"
        );
        scratch.root(&["util", "app", "guest"], &own);
    };
    let embedded = |guest: &str| {
        let deps = format!("leaf = \"1\"\nutil = true\nguest = {guest}\n");
        let manifest = format!("[package]\nname = \"app\"\n\n[deps]\n{deps}");
        scratch.write("app/subrosa.toml", &manifest);
    };
    let program = "static GUEST: &[u8] = include_bytes!(env!(\"CARGO_BIN_FILE_GUEST\"));\n\n\
                   fn main() {\n    println!(\"{} {}\", util::greet(), GUEST.len());\n}\n";
    let vendor = (release, &*host, &*hash);
    root(vendor, domain);
    embedded("{ artifact = \"bin\" }");
    scratch.write("app/src/main.rs", program);
    scratch.write(
        "guest/subrosa.toml",
        "[package]\nname = \"guest\"\nedition = \"2021\"\n",
    );
    scratch.write("guest/src/main.rs", "fn main() {\n    println!(\"guest\");\n}\n");
    scratch.write("registry/le/af/leaf", &super::sources::registry_line("leaf", "", '1'));
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    let leaf = super::sources::registry_tree("leaf", '1');
    let manifest = "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\nedition = \"2021\"\n";
    scratch.write(&format!("{leaf}/Cargo.toml"), manifest);
    scratch.write(&format!("{leaf}/src/lib.rs"), "pub fn leaf() {}\n");
    let index = format!("index={}", scratch.0.join("registry").display());
    // The exit code, the crate of each start, the requests, and the output.
    let run = |dir: &Path, args: &[&str]| {
        let mut command = scratch.command(&[&["--format", "json", "--set", &index], args].concat());
        let output = command.current_dir(dir).output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let starts = super::compiled(&stdout);
        (output.status.code(), starts, origin::taken(&log), stdout)
    };
    let none = Vec::<String>::new;
    let passes = |args: &[&str], starts: &[&str], asked: &[String]| {
        let (code, started, requests, stdout) = run(&scratch.0, args);
        assert_eq!((code, &*requests), (Some(0), asked), "{args:?}: {stdout}");
        assert_eq!(started, starts, "{args:?}");
        stdout
    };
    let fails = |args: &[&str], asked: &[String], (code, message): (&str, &str), more: &str| {
        let (exit, started, requests, stdout) = run(&scratch.0, args);
        assert_eq!(
            (exit, started, &*requests),
            (Some(1), none(), asked),
            "{args:?}: {stdout}"
        );
        let error = &super::diagnostics_of(&stdout)[0];
        assert_eq!((error.get("code").text(), error.get("message").text()), (code, message));
        let texts = [error.get("notes").texts(), error.get("help").texts()].concat();
        assert!(texts.contains(&more), "{args:?}: {texts:?}");
    };
    let build = ["build", "--locked", "-p", "app"];
    let asked = [format!("/{host}.tar.gz 200")];
    passes(&["lock"], &[], &[]);
    passes(&["check", "-p", "util"], &["util"], &[]);
    // The build takes the result of `leaf` from the store, but its summary counts the compile beside the install.
    scratch.write("app/src/main.rs", "fn main() {\n    1\n}\n");
    let (code, started, requests, stdout) = run(&scratch.0, &build);
    assert_eq!((code, &requests), (Some(1), &asked.to_vec()), "{stdout}");
    assert_eq!(started, ["app", "guest", "util"], "{stdout}");
    assert!(stdout.contains("\"compiled\":4,\"reused\":0"), "{stdout}");
    scratch.write("app/src/main.rs", program);
    passes(&build, &["app"], &[]);
    let bytes = fs::read(app(&scratch)).unwrap();
    for sysroot in [pinned::sysroot(), &old] {
        let library = format!("/rustc/{}", field(sysroot, "commit-hash: "));
        assert!(
            bytes.windows(library.len()).any(|at| at == library.as_bytes()),
            "{library}"
        );
    }
    passes(&build, &[], &[]);
    passes(&[&build[..], &["--release"]].concat(), &["app", "leaf", "util"], &[]);
    passes(&[&build[..], &["--sanitize", "address", "--plan"]].concat(), &[], &[]);
    let second = beside.join("second");
    for file in [
        "subrosa.toml",
        "subrosa.lock",
        "subrosa.guest.lock",
        "util/subrosa.toml",
        "util/src/lib.rs",
        "app/subrosa.toml",
        "app/src/main.rs",
        "guest/subrosa.toml",
        "guest/src/main.rs",
    ] {
        fs::create_dir_all(second.join(file).parent().unwrap()).unwrap();
        fs::copy(scratch.0.join(file), second.join(file)).unwrap();
    }
    let (code, started, requests, stdout) = run(&second, &build);
    assert_eq!((code, started, requests), (Some(0), none(), none()), "{stdout}");
    scratch.write("app/src/main.rs", &program.replace("{} {}", "{}, {}"));
    passes(&build, &["app"], &[]);
    let listed = passes(&["toolchain", "list"], &[], &[]);
    let found = format!("\"origin\":\"managed\",\"channel\":\"nightly-vm\",\"release\":\"{release}\"");
    assert!(listed.contains(&found), "{listed}");
    // The name starts as that of a channel does, and the dist has no such channel.
    passes(&["--set", &format!("dist={url}"), "update"], &[], &[]);
    let unused = passes(&["toolchain", "remove", "--unused", "--plan"], &[], &[]);
    assert!(unused.contains("\"reason\":\"workspace selection\""), "{unused}");

    // The archive holds the library of the host alone.
    embedded("{ artifact = \"bin\", target = \"riscv32im-risc0-zkvm-elf\" }");
    let build = ["build", "-p", "app"];
    let library = "the toolchain `nightly-vm` has no standard library for `riscv32im-risc0-zkvm-elf`";
    let help = format!("name an archive that holds it in `[toolchains.nightly-vm.archives.{host}]`");
    fails(&build, &[], ("SR2003", library), &help);
    root(
        vendor,
        "[target.riscv32im-risc0-zkvm-elf]\ntoolchain = \"nightly-vm\"\n",
    );
    fails(&build, &[], ("SR2003", library), &help);
    embedded("{ artifact = \"bin\" }");
    root(vendor, &format!("{domain}\n[lints.clippy]\nall = \"deny\"\n"));
    passes(&["check", "-p", "guest"], &["guest"], &[]);

    root(("1.77", &host, &hash), domain);
    let other = format!("the archive of `nightly-vm` for `{host}` holds rustc {release}, not rustc 1.77.0");
    let help = format!("set `release = \"{release}\"` in `[toolchains.nightly-vm]`, or name an archive of the release");
    fails(&build, &[], ("SR2004", &other), &help);
    let zero = "0".repeat(64);
    root((release, &host, &zero), domain);
    let refused = format!(
        "the archive of `nightly-vm` for `{host}` is refused: the archive has the checksum sha256:{hash}, not sha256:{zero}"
    );
    let from = format!("subrosa downloaded it from `{url}/{host}.tar.gz`, and wrote no record of it");
    fails(&build, &asked, ("SR2004", &refused), &from);

    let there = "x86_64-unknown-vendor";
    root((release, there, &hash), domain);
    passes(&["lock"], &[], &[]);
    passes(&["check", "-p", "util"], &[], &[]);
    let missing = format!("the toolchain `nightly-vm` has no archive for `{host}`");
    let named = format!("`subrosa.toml` names one for `{there}`");
    fails(&build, &[], ("SR2001", &missing), &named);
}

/// Contract: the project file of an editor names one toolchain, so it holds the crates that one compiler builds: that of
/// the package of the path. A package of a domain with its own compiler gets the library sources of that compiler.
/// Catches the library of the project for a package of the domain, and a crate of the domain in the project file of its
/// user, where it takes the wrong library. Oracle: the directory of each toolchain, and the crates of each package by hand.
#[test]
fn an_editor_gets_the_library_sources_of_the_compiler_of_the_package() {
    let (release, old) = super::old_rustc();
    let scratch = Scratch::new("two-compilers-editor");
    let linked = scratch.0.parent().unwrap().join("linked");
    super::support::linked(&linked, &old, &[]);
    let core = linked.join("lib/rustlib/src/rust/library/core/src/lib.rs");
    fs::create_dir_all(core.parent().unwrap()).unwrap();
    fs::write(core, "").unwrap();
    let domain = format!("\n[domains.gen]\nmembers = [\"gen\"]\ntoolchain = \"{release}\"\n");
    scratch.root(&["app", "gen"], &domain);
    let app = "[package]\nname = \"app\"\n\n[build-deps]\ngen = { artifact = \"bin\" }\n";
    scratch.write("app/subrosa.toml", app);
    let script = "fn main() {\n    std::env::var(\"CARGO_BIN_FILE_GEN\").unwrap();\n}\n";
    scratch.write("app/build.rs", script);
    scratch.write("app/src/main.rs", "fn main() {}\n");
    scratch.write("gen/subrosa.toml", "[package]\nname = \"gen\"\nedition = \"2021\"\n");
    scratch.write("gen/src/main.rs", "fn main() {}\n");
    let key = format!("toolchains.{release}={}", linked.display());
    let own = Path::new(pinned::sysroot());
    for (package, sysroot, crates) in [
        ("app", own, &["app", "build_script_build"][..]),
        ("gen", &linked, &["gen"]),
    ] {
        let output = scratch.sr(&["--set", &key, "editor", "project", package]);
        assert_eq!(output.status.code(), Some(0));
        let line = Json::parse(&String::from_utf8(output.stdout).unwrap());
        let project = line.get("project");
        let items = project.get("crates").items();
        let mut names: Vec<&str> = items.iter().map(|krate| krate.get("display_name").text()).collect();
        names.sort_unstable();
        let taken = fs::canonicalize(project.get("sysroot").text()).unwrap();
        assert_eq!((taken, &names[..]), (fs::canonicalize(sysroot).unwrap(), crates));
    }
}

/// Contract: one doc directory holds the crates of one compiler. A lock domain that names only a profile has the compiler
/// of the project, so its crates stay. Those of a domain with its own compiler stay out, and SR4027 names each one.
/// Catches a crate that the docs leave out for its profile. Oracle: the page of each crate, by hand.
#[test]
fn docs_leave_out_the_crates_of_another_compiler_alone() {
    let (release, old) = super::old_rustc();
    let scratch = Scratch::new("two-compilers-doc");
    scratch.write("gen/subrosa.toml", "[package]\nname = \"gen\"\nedition = \"2021\"\n");
    scratch.write("gen/src/lib.rs", "pub fn seven() -> u8 {\n    7\n}\n");
    let key = format!("toolchains.{release}={old}");
    let left = "[SR4027]: the docs leave out the crate `gen` of `gen 0.0.0`\n  = note: another compiler builds the crate `util`";
    for (names, own) in [
        (format!("toolchain = \"{release}\""), false),
        ("profile = \"release\"".to_owned(), true),
    ] {
        let domain = format!("\n[domains.gen]\nmembers = [\"gen\"]\n{names}\n");
        scratch.root(&["util", "gen"], &domain);
        let output = scratch.sr(&["--set", &key, "doc"]);
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            (output.status.code(), stderr.contains(left)),
            (Some(0), !own),
            "{stderr}"
        );
        let pages = ["util", "gen"].map(|name| scratch.0.join("target/doc").join(name).join("index.html").is_file());
        assert_eq!(pages, [true, own], "{names}");
    }
}

/// Contract: `sr check --msrv` proves the `rust-version` of a member with the compiler of that release, also in a domain
/// that names its compiler. A program of such a domain builds with the compiler of the domain for each of its users, so
/// the `rust-version` of a user bounds nothing in it.
/// Catches a `rust-version` that a newer compiler of the domain proves, and SR4020 or a compile error for the program of
/// the domain in the check of its user.
/// Oracle: Rust 1.79 made `const` blocks stable, so rustc 1.78 stops at the one of `gen` with E0658.
#[test]
fn a_rust_version_bounds_no_program_of_a_domain_with_its_own_compiler() {
    let (release, old) = super::old_rustc();
    let scratch = Scratch::new("two-compilers-msrv");
    let domain = format!(
        "\n[domains.gen]\nmembers = [\"gen\"]\ntoolchain = \"{}\"\n",
        pinned::channel()
    );
    scratch.root(&["app", "gen"], &domain);
    let app = "[package]\nname = \"app\"\nedition = \"2021\"\nrust-version = \"1.78\"\n\n[build-deps]\ngen = { artifact = \"bin\" }\n";
    scratch.write("app/subrosa.toml", app);
    scratch.write(
        "app/build.rs",
        "fn main() {\n    std::env::var(\"CARGO_BIN_FILE_GEN\").unwrap();\n}\n",
    );
    scratch.write("app/src/main.rs", "fn main() {}\n");
    scratch.write(
        "gen/src/main.rs",
        "fn main() {\n    println!(\"{}\", const { 1 });\n}\n",
    );
    let check = |minimum: &str, package: &str| {
        let manifest = format!("[package]\nname = \"gen\"\nedition = \"2021\"\nrust-version = \"{minimum}\"\n");
        scratch.write("gen/subrosa.toml", &manifest);
        let output = scratch.sr(&[
            "--set",
            &format!("toolchains.{release}={old}"),
            "check",
            "--msrv",
            "-p",
            package,
        ]);
        (output.status.code(), String::from_utf8(output.stderr).unwrap())
    };
    let (code, stderr) = check("1.79", "app");
    assert_eq!(code, Some(0), "{stderr}");
    let (code, stderr) = check("1.78", "gen");
    assert!(code == Some(1) && stderr.contains("error[E0658]"), "{stderr}");
}

/// The program `app` of a build of `scratch`.
fn app(scratch: &Scratch) -> PathBuf {
    (scratch.0.join("target/debug")).join(format!("app{}", std::env::consts::EXE_SUFFIX))
}

/// Contract: a compile with a backend of a path takes that library as an input. An unchanged build compiles nothing. Other
/// bytes compile each unit again, and the earlier bytes give the earlier results. Only LLVM writes `.dwo` files, so a
/// Linux object of another backend holds its debug data. Catches a backend whose loader lines `sr` cannot read: no
/// result of it is then kept, and each build compiles each unit again. Catches a record with no backend, whose result
/// outlives the library. Catches a profile that asks another backend for `.dwo` files, where the compile fails. Oracle:
/// Cargo with the same key compiles two units, and nothing the second time. The backend is the one of the compiler
/// behind a library of this test.
#[cfg(all(
    feature = "toolchain",
    any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))
))]
#[test]
fn a_backend_of_a_path_is_an_input_of_each_compile() {
    let scratch = Scratch::new("path-backend");
    // rustc takes a name with a point as a path.
    let library = scratch.0.join("backend/made.so");
    let make = |version: u8| {
        let source = format!(
            "#![feature(rustc_private)]\nextern crate rustc_codegen_llvm;\nextern crate rustc_codegen_ssa;\n\
             extern crate rustc_driver;\n#[unsafe(no_mangle)]\npub static VERSION: u8 = {version};\n\
             #[unsafe(no_mangle)]\npub fn __rustc_codegen_backend() -> \
             Box<dyn rustc_codegen_ssa::traits::CodegenBackend> {{\n    \
             rustc_codegen_llvm::LlvmCodegenBackend::new()\n}}\n"
        );
        scratch.write("backend/made.rs", &source);
        let rustc = Path::new(pinned::sysroot()).join("bin/rustc");
        let args = [
            "--edition=2024",
            "--crate-type=dylib",
            "-Cprefer-dynamic",
            "made.rs",
            "-o",
            "new",
        ];
        let made = Command::new(rustc)
            .args(args)
            .current_dir(scratch.0.join("backend"))
            .status();
        assert!(made.unwrap().success());
        let bytes = fs::read(scratch.0.join("backend/new")).unwrap();
        fs::rename(scratch.0.join("backend/new"), &library).unwrap();
        bytes
    };
    let first = make(1);
    let flag = format!("-Zcodegen-backend={}", library.display());
    scratch.root(
        &["util", "app"],
        &format!("\n[profile.dev]\nrustflags = [\"{flag}\"]\n"),
    );
    let build = || {
        let built = scratch.sr(&["build"]);
        assert_eq!(built.status.code(), Some(0));
        summary(&built)
    };
    let (compiled, reused) = (
        "profile=dev · 2 compiled, 0 reused\n",
        "profile=dev · 0 compiled, 2 reused\n",
    );
    assert_eq!((&*build(), &*build()), (compiled, reused));
    assert_ne!(make(2), first);
    assert_eq!((&*build(), &*build()), (compiled, reused));
    fs::write(scratch.0.join("backend/new"), &first).unwrap();
    fs::rename(scratch.0.join("backend/new"), &library).unwrap();
    assert_eq!(build(), reused);
}
