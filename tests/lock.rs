//! End-to-end `sr lock`: the real binary on one-package projects, a copy of `tests/fixtures/registry`, and scratch
//! stores.

use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use crate::support::{cargo, git, origin, pinned, reaped, scratch, unwaited};
#[path = "support/refusing.rs"]
mod refusing;
use refusing::REFUSING;

/// A project, a copy of the fixture registry, and a store, removed on drop.
struct Scratch(scratch::Scratch);

impl Scratch {
    fn new(name: &str, deps: &str) -> Self {
        let dir = scratch::Scratch::new(name).unwrap();
        let scratch = Self(dir);
        scratch.write(
            "project/subrosa.toml",
            &format!("[package]\nname = \"app\"\n\n[deps]\n{deps}"),
        );
        let fixture = crate::support::scratch::root().join("tests/fixtures/registry");
        for file in ["config.json", "al/ph/alpha", "be/ta/beta", "ga/mm/gamma"] {
            scratch.write(
                &format!("registry/{file}"),
                &fs::read_to_string(fixture.join(file)).unwrap(),
            );
        }
        scratch
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.0.join(path)).unwrap()
    }

    /// Removes the engine state, so the next run computes each query again and reads the lock.
    fn forget(&self) {
        fs::remove_dir_all(self.0.join("store/state")).unwrap();
    }

    /// Runs `sr --set store=<scratch> --set index=<scratch>/<index> <args>` in the project. An `index` of `http` is the
    /// URL of the index.
    fn sr(&self, index: &str, args: &[&str]) -> Output {
        self.sr_with(index, args, &[])
    }

    fn sr_with(&self, index: &str, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.command(index, args).envs(env.iter().copied()).output().unwrap()
    }

    fn command(&self, index: &str, args: &[&str]) -> Command {
        let store = format!("store={}", self.0.join("store").display());
        let index = match index.starts_with("http") {
            true => format!("index={index}"),
            false => format!("index={}", self.0.join(index).display()),
        };
        let mut command = crate::support::sr(self.0.join("project"));
        command.args(["--set", &store, "--set", &index]);
        for (key, value) in pinned::keys(pinned::channel(), pinned::sysroot()) {
            command.args(["--set", &format!("{key}={value}")]);
        }
        command.args(args);
        cargo::host(&mut command);
        command
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

/// The checksum of the fixture line whose `cksum` ends in `digit`.
fn checksum(digit: char) -> String {
    format!("{}{digit}", "a".repeat(63))
}

/// `document`, a CycloneDX document with no serial number, with the number that its BLAKE3 gives: the first 32 digits
/// as a UUID, with an 8 at the places of the version and of the variant (RFC 9562).
fn numbered(document: &str) -> String {
    let mut serial = String::new();
    for (at, digit) in subrosa::digest::B3::of(document.as_bytes())
        .hex()
        .digits(32)
        .chars()
        .enumerate()
    {
        if matches!(at, 8 | 12 | 16 | 20) {
            serial.push('-');
        }
        serial.push(if matches!(at, 12 | 16) { '8' } else { digit });
    }
    document.replacen(
        r#""version":1"#,
        &format!(r#""serialNumber":"urn:uuid:{serial}","version":1"#),
        1,
    )
}

/// A tool locks its own dependencies. Changing its version preserves the application and each other tool.
/// A version-matched tool takes the locked library version. An ambiguous or absent library preserves the last lock.
#[test]
fn locked_tools_use_independent_solutions() {
    let scratch = Scratch::new("tool-solutions", "beta = '0.3'\n");
    let manifest = scratch.read("project/subrosa.toml");
    scratch.write(
        "registry/ga/mm/gamma",
        &scratch.read("registry/al/ph/alpha").replace("alpha", "gamma"),
    );
    let declare = |alpha: &str, library: &str| {
        scratch.write(
            "project/subrosa.toml",
            &format!("{manifest}\n[tools]\nalpha = '{alpha}'\ngamma = {{ version-from = '{library}' }}\n"),
        );
    };
    let mut other = String::new();
    for (version, identity, exact) in [("2", "alpha 2", "2.0.0"), ("=1.0.0", "alpha 1", "1.0.0")] {
        declare(version, "alpha");
        let result = scratch.sr("registry", &["lock"]);
        assert_eq!(result.status.code(), Some(0), "{}", text(&result.stderr));
        let lock = scratch.read("project/subrosa.lock");
        let (application, tools) = lock.split_once("\n[tool.alpha]").unwrap();
        assert_eq!(application, locked("", false).replacen("1.0\"", "1.2\"", 1));
        let (alpha, gamma) = tools.split_once("\n[tool.gamma]").unwrap();
        assert!(
            alpha.contains(&format!(
                "root = \"{identity}\"\n\n[tool.alpha.package.\"{identity}\"]\nversion = \"{exact}\"\n"
            )),
            "{alpha}"
        );
        assert!(
            gamma.contains("root = \"gamma 1\"\n\n[tool.gamma.package.\"gamma 1\"]\nversion = \"1.1.0\"\n"),
            "{gamma}"
        );
        if other.is_empty() {
            other = gamma.to_owned();
        } else {
            assert_eq!(gamma, other);
        }
    }
    let kept = scratch.read("project/subrosa.lock");
    declare("2", "absent");
    let refused = scratch.sr("registry", &["lock"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(text(&refused.stderr).contains("needs exactly one locked package named `absent`"));
    assert_eq!(scratch.read("project/subrosa.lock"), kept);
}

/// An offline tool update solves the selected tool again. A changed index invalidates the application proof
/// even when the manifest and the lock still have the same bytes.
#[test]
fn an_offline_tool_update_checks_the_application_indexes() {
    let scratch = Scratch::new("offline-tool", "beta = '0.3'\n\n[tools]\nalpha = '2'\ngamma = '1'\n");
    let alpha = scratch.read("registry/al/ph/alpha");
    scratch.write("registry/ga/mm/gamma", &alpha.replace("alpha", "gamma"));
    let (url, _) = sparse(scratch.0.join("registry"));
    let run = |args: &[&str]| {
        let output = scratch.sr(&url, args);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}{}",
            text(&output.stderr),
            text(&output.stdout)
        );
        text(&output.stdout)
    };
    run(&["lock"]);
    let original = scratch.read("project/subrosa.lock");
    let update = ["update", "--tool", "gamma", "--offline"];
    run(&update);
    assert_eq!(scratch.read("project/subrosa.lock"), original);
    let result = run(&[
        "update",
        "--tool",
        "gamma",
        "--offline",
        "--precise",
        "1.0.0",
        "--format",
        "json",
    ]);
    let changed = scratch.read("project/subrosa.lock");
    let split = "\n[tool.gamma]";
    assert_eq!(
        changed.split_once(split).unwrap().0,
        original.split_once(split).unwrap().0
    );
    assert!(
        changed.contains("[tool.gamma.package.\"gamma 1\"]\nversion = \"1.0.0\""),
        "{changed}"
    );
    assert!(result.contains(r#""requests":1,"#), "{result}");

    // Refresh the store without the old lock. Restore the exact input of the earlier update.
    scratch.write("registry/al/ph/alpha", &alpha.replace(&checksum('2'), &checksum('9')));
    fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
    run(&["lock"]);
    scratch.write("project/subrosa.lock", &original);
    let refused = scratch.sr(&url, &update);
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused.stderr));
    assert!(text(&refused.stderr).contains("error[SR6011]: the checksum of `alpha 1.1.0`"));
    assert_eq!(scratch.read("project/subrosa.lock"), original);
}

/// A clean merge can leave a tool declaration beside another solution. A locked preview, run or fetch
/// must reject the wrong version or source before requesting a package from either registry.
#[test]
fn locked_tools_check_the_root_before_acquisition() {
    let scratch = Scratch::new("tool-replay", "");
    scratch.write("project/subrosa.toml", "[package]\nname='app'\n");
    let missing = scratch.sr("registry", &["install", "--plan", "--locked"]);
    assert_eq!(missing.status.code(), Some(1), "{missing:?}");
    assert!(text(&missing.stderr).contains("SR6008") && missing.stdout.is_empty());
    let manifest = "[package]\nname='app'\n[tools]\nalpha='1'\n";
    scratch.write("project/subrosa.toml", manifest);
    scratch.write("project/src/lib.rs", "");
    let locked = scratch.sr("registry", &["lock"]);
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    let original = scratch.read("project/subrosa.lock");
    let (url, hits) = sparse(scratch.0.join("registry"));
    for (declaration, lock) in [
        (manifest.replace("alpha='1'", "alpha='2'"), original.clone()),
        (
            manifest.to_owned(),
            original.replace("alpha 1", "alpha 2").replace("1.1.0", "2.0.0"),
        ),
        (manifest.to_owned(), original.replace("alpha 1", "gamma 1")),
        (
            manifest.to_owned(),
            original.replace("alpha 1", "alpha 1 (registry other)"),
        ),
    ] {
        scratch.write("project/subrosa.toml", &declaration);
        scratch.write("project/subrosa.lock", &lock);
        for args in [
            &["tool", "run", "alpha", "--locked", "--plan"][..],
            &["tool", "run", "alpha", "--locked"],
            &["fetch", "--locked"],
        ] {
            let out = scratch.sr(&url, args);
            assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
            assert!(text(&out.stderr).contains("SR6008"), "{args:?}: {out:?}");
            assert!(origin::taken(&hits).is_empty());
            assert_eq!(scratch.read("project/subrosa.lock"), lock);
        }
    }
}

/// A member edits the root tool solution. A binary name may start with a digit.
/// Updating a tool must not move a library of the same name.
#[test]
fn tool_edits_preserve_the_library_and_member() {
    let scratch = Scratch::new("tool-edits", "");
    let member = "[package]\nname='app'\n[deps]\nalpha='1'\n";
    scratch.write("project/app/subrosa.toml", member);
    scratch.write(
        "project/subrosa.toml",
        "[workspace]\nmembers=['app']\n[tools]\n# Keep this comment.\n",
    );
    let index = scratch.read("registry/al/ph/alpha");
    scratch.write("registry/al/ph/alpha", index.split_inclusive('\n').next().unwrap());
    let run = |args: &[&str]| {
        let result = scratch
            .command("registry", args)
            .current_dir(scratch.0.join("project/app"))
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(0), "{}", text(&result.stderr));
        scratch.read("project/subrosa.lock")
    };
    let base = run(&["lock"]);
    let with_tools = base.replacen("version = \"1.0\"", "version = \"1.2\"", 1);
    let first = run(&["add", "--tool", "alpha@1", "--bin", "2pdf"]);
    let (app, tool) = first.split_once("\n[tool.alpha]").unwrap();
    assert_eq!(app, with_tools);
    assert!(tool.contains("version = \"1.0.0\""), "{tool}");
    let manifest = scratch.read("project/subrosa.toml");
    assert!(
        manifest.contains("# Keep this comment.") && manifest.contains("bin = \"2pdf\""),
        "{manifest}"
    );
    scratch.write("registry/al/ph/alpha", &index);
    let next = run(&["update", "--tool", "alpha"]);
    let (app, tool) = next.split_once("\n[tool.alpha]").unwrap();
    assert_eq!(app, with_tools);
    assert!(tool.contains("version = \"1.1.0\""), "{tool}");
    assert_eq!(scratch.read("project/subrosa.toml"), manifest);
    assert_eq!(run(&["remove", "--tool", "alpha"]), base);
    assert_eq!(scratch.read("project/app/subrosa.toml"), member);
}

fn probe_registry(scratch: &Scratch) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let (url, hits) = sparse(scratch.0.join("registry"));
    scratch.write(
        "registry/config.json",
        &format!(r#"{{"dl":"{url}/dl/{{crate}}-{{version}}.crate"}}"#),
    );
    let versions = [
        (
            "1.2.3",
            "25f16bf5c9f6411e5f5837f42cec2b6289a25c8fb5070d376db87c05111d4e3a",
        ),
        (
            "2.0.0",
            "2e5606be84e25c02a58e7da478f20cf180c9ee54d7d733c7d3822a1241eb92d6",
        ),
    ];
    let mut index = String::new();
    for (version, digest) in &versions {
        writeln!(
            index,
            r#"{{"name":"probe","vers":"{version}","deps":[],"cksum":"{digest}","features":{{}},"yanked":false,"pubtime":"2025-01-01T00:00:00Z"}}"#
        )
        .unwrap();
    }
    scratch.write("registry/pr/ob/probe", &index);
    let download = scratch.0.join("registry/dl");
    fs::create_dir_all(&download).unwrap();
    fs::write(
        download.join("probe-1.2.3.crate"),
        include_bytes!("fixtures/gzip/probe-1.2.3.crate"),
    )
    .unwrap();
    (url, hits)
}

/// Personal installs ignore a broken checkout. A failed update, a cache loss and rollback preserve working tools.
#[test]
fn personal_tools_keep_their_own_solution() {
    let scratch = Scratch::new("personal-tools", "");
    let (url, hits) = probe_registry(&scratch);
    let index = scratch.read("registry/pr/ob/probe");
    scratch.write("registry/pr/ob/probe", index.split_inclusive('\n').next().unwrap());
    scratch.write("project/subrosa.toml", "not a manifest");
    let home = scratch.0.join("home");
    fs::create_dir(&home).unwrap();
    let install = |args: &[&str]| {
        let mut command = scratch.command(&url, &[]);
        command
            .env("HOME", &home)
            .env("APPDATA", &home)
            .env("XDG_CONFIG_HOME", &home)
            .args(["--set", &format!("toolchains.stable={}", pinned::sysroot())])
            .args(args);
        command
    };
    let run = |args: &[&str], expected| {
        let out = install(args).output().unwrap();
        assert_eq!(out.status.code(), Some(expected), "{args:?} {out:?}");
        text(if expected == 0 { &out.stdout } else { &out.stderr })
    };
    let plan = run(&["install", "probe", "--plan", "--format", "json"], 0);
    assert!(
        plan.contains(r#""scope":"user""#) && plan.contains(r#""type":"tool-plan""#),
        "{plan}"
    );
    let constrained = run(
        &["install", "probe@^1", "--bin", "probe", "--plan", "--format", "json"],
        0,
    );
    for field in [
        r#""package":"probe""#,
        r#""requirement":"^1""#,
        r#""bin":"probe""#,
        r#""acquisition":"build from source""#,
    ] {
        assert!(constrained.contains(field), "{constrained}");
    }
    assert!(origin::taken(&hits).is_empty());
    let mut concurrent = reaped::Reaped(Some(
        install(&["install", "probe"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    let first = run(&["install", "probe"], 0);
    let other = concurrent.0.take().unwrap().wait_with_output().unwrap();
    assert_eq!(other.status.code(), Some(0), "{}", text(&other.stderr));
    let bin = PathBuf::from(first.trim_end().rsplit_once("  ").unwrap().1);
    assert!(text(&other.stdout).contains(&bin.display().to_string()));
    assert!(bin.starts_with(&home), "{first}");
    let version = || text(&Command::new(&bin).output().unwrap().stdout);
    assert_eq!(version(), "1.2.3 []\n");
    assert!(run(&["tool", "list", "--format", "json"], 0).contains(r#""version":"1.2.3""#));
    assert!(!scratch.0.join("project/subrosa.lock").exists());
    origin::taken(&hits);
    assert!(run(&["install", "probe", "--offline"], 0).starts_with("unchanged"));
    assert!(origin::taken(&hits).is_empty());
    scratch.write("registry/pr/ob/probe", &index);
    scratch.write("registry/dl/probe-2.0.0.crate", "corrupt archive");
    assert!(run(&["tool", "update", "probe"], 1).contains("error[SR"));
    assert_eq!(version(), "1.2.3 []\n");
    fs::write(
        scratch.0.join("registry/dl/probe-2.0.0.crate"),
        include_bytes!("fixtures/gzip/probe-2.0.0.crate"),
    )
    .unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        let held = fs::File::options().read(true).share_mode(0).open(&bin).unwrap();
        let busy = run(&["tool", "update", "probe"], 1);
        assert!(
            busy.contains("SR5013") && busy.contains("close running tools"),
            "{busy}"
        );
        drop(held);
        assert_eq!(version(), "1.2.3 []\n");
    }
    run(&["tool", "update", "probe"], 0);
    assert_eq!(version(), "2.0.0 []\n");
    scratch::wait_for_flushes(&scratch.0.join("store"), false).unwrap();
    fs::rename(scratch.0.join("store"), scratch.0.join("old-store")).unwrap();
    run(&["tool", "rollback", "probe", "--offline"], 0);
    assert_eq!(version(), "1.2.3 []\n");
    run(&["install", "probe@1"], 0);
    run(&["tool", "update", "probe"], 0);
    assert_eq!(version(), "1.2.3 []\n");
    assert!(run(&["tool", "list", "--format", "json"], 0).contains(r#""requirement":"1""#));
    let outside = home.join("scratch");
    fs::create_dir(&outside).unwrap();
    for args in [&["--plan"][..], &[]] {
        let rejected = install(&["tool", "run", "probe@^1"])
            .args(args)
            .current_dir(&outside)
            .output()
            .unwrap();
        assert_eq!(rejected.status.code(), Some(2), "{rejected:?}");
        assert!(text(&rejected.stderr).contains("SR0004"));
    }
    let once = install(&["tool", "run", "probe@1.2.3", "--", "tmp"])
        .current_dir(&outside)
        .output()
        .unwrap();
    assert_eq!(text(&once.stdout), "1.2.3 [\"tmp\"]\n", "{}", text(&once.stderr));
    assert_eq!(version(), "1.2.3 []\n");
    assert!(!outside.join("subrosa.lock").exists());
    // An interrupted directory replacement can leave the active set in the staging directory.
    let dir = bin.parent().unwrap();
    let stage = dir.with_file_name("tool-owners").join("staging");
    fs::create_dir(&stage).unwrap();
    fs::rename(dir, stage.join("previous")).unwrap();
    assert!(run(&["tool", "list"], 0).contains("probe 1.2.3"));
    assert_eq!(version(), "1.2.3 []\n");
    let original = fs::read(&bin).unwrap();
    fs::write(&bin, b"foreign").unwrap();
    for args in [
        &["tool", "list"][..],
        &["uninstall", "probe", "--plan"],
        &["uninstall", "probe"],
    ] {
        assert!(run(args, 1).contains("SR5013"));
    }
    assert_eq!(fs::read(&bin).unwrap(), b"foreign");
    fs::write(&bin, original).unwrap();
    run(&["uninstall", "probe"], 0);
    assert!(!bin.exists());
    assert_eq!(run(&["tool", "list"], 0), "");
}

/// Two worktrees share a single production build for one locked tool. Each tool receives the original arguments.
/// Offline reuse starts no compile and makes no registry request. An unsuccessful acquisition preserves the installed copy.
#[test]
fn a_locked_tool_runs_from_verified_bytes() {
    let scratch = Scratch::new("run-locked-tool", "");
    let project = scratch.0.join("project");
    let second = scratch.0.join("second");
    let manifest = format!(
        "[package]\nname='app'\n[toolchain]\nchannel='{}'\n[tools]\nprobe='1'\n",
        pinned::channel()
    );
    scratch.write("project/subrosa.toml", &manifest);
    scratch.write("project/src/lib.rs", "");
    let (url, hits) = probe_registry(&scratch);
    let download = scratch.0.join("registry/dl");
    let good = |output: Output| {
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        text(&output.stdout)
    };
    good(scratch.sr(&url, &["lock"]));
    git::run(&project, &["init", "-q"]);
    git::run(&project, &["add", "."]);
    git::run(&project, &["commit", "-qm", "locked project"]);
    git::run(
        &project,
        &["worktree", "add", "--detach", second.to_str().unwrap(), "HEAD"],
    );
    let invoke = |dir: &Path, trace: &str, offline: bool| {
        let trace = scratch.0.join(trace);
        let mut command = scratch.command(
            &url,
            &["--trace", trace.to_str().unwrap(), "tool", "run", "probe", "--locked"],
        );
        if offline {
            command.arg("--offline");
        }
        command
            .args(["--", "two words", "--flag"])
            .current_dir(dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        reaped::Reaped(Some(command.spawn().unwrap()))
    };
    let finish = |mut child: reaped::Reaped| good(child.0.take().unwrap().wait_with_output().unwrap());
    scratch::wait_for_flushes(&scratch.0.join("store"), false).unwrap();
    fs::rename(scratch.0.join("store"), scratch.0.join("before-fetch")).unwrap();
    good(scratch.sr(&url, &["fetch", "--locked"]));
    assert!(
        origin::taken(&hits)
            .iter()
            .any(|path| path.contains("probe-1.2.3.crate"))
    );
    let preview = good(scratch.sr(
        &url,
        &["tool", "run", "probe", "--locked", "--plan", "--format", "json"],
    ));
    assert!(preview.contains(r#""version":"1.2.3""#), "{preview}");
    let first = invoke(&project, "cold-a", true);
    let other = invoke(&second, "cold-b", true);
    let expected = "1.2.3 [\"two words\", \"--flag\"]\n";
    assert_eq!(finish(first), expected);
    assert_eq!(finish(other), expected);
    let compiles = |file: &str| {
        scratch
            .read(file)
            .lines()
            .filter(|event| event.contains(r#""name":"probe","cat":"action""#) && event.contains(r#""reason":"ran""#))
            .count()
    };
    assert_eq!(compiles("cold-a") + compiles("cold-b"), 1);
    assert!(origin::taken(&hits).is_empty());
    for selector in ["absent", "probe@2.0.0"] {
        let refused = scratch.sr(&url, &["tool", "run", selector, "--locked"]);
        assert_eq!(refused.status.code(), Some(1));
        assert!(text(&refused.stderr).contains("SR6008"), "{}", text(&refused.stderr));
        assert!(origin::taken(&hits).is_empty());
    }
    assert_eq!(finish(invoke(&second, "warm", true)), expected);
    assert_eq!(compiles("warm"), 0);
    assert!(origin::taken(&hits).is_empty());
    // An unlocked one-off must never authorize the same selector in a later locked request.
    scratch.write("unlocked/subrosa.toml", manifest.split_once("[tools]").unwrap().0);
    scratch.write("unlocked/src/lib.rs", "");
    let unlocked = |args: &[&str]| {
        scratch
            .command(&url, &["tool", "run", "probe@1.2.3"])
            .args(args)
            .current_dir(scratch.0.join("unlocked"))
            .output()
            .unwrap()
    };
    assert_eq!(good(unlocked(&[])), "1.2.3 []\n");
    origin::taken(&hits);
    let refused = unlocked(&["--locked"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(text(&refused.stderr).contains("SR6008"));
    assert!(origin::taken(&hits).is_empty());
    let prepared = good(scratch.sr(&url, &["install", "--locked", "--offline"]));
    let artifact = PathBuf::from(prepared.trim_end().rsplit_once("  ").unwrap().1);
    assert!(!scratch.0.join("store/bin").exists());
    good(scratch.sr(&url, &["tool", "install", "--locked", "--offline"]));
    let installed = scratch
        .0
        .join("store/bin")
        .join(format!("probe{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(good(Command::new(&installed).output().unwrap()), "1.2.3 []\n");
    scratch.write("second/subrosa.toml", &manifest.replace("probe='1'", "probe='2'"));
    good(scratch.command(&url, &["lock"]).current_dir(&second).output().unwrap());
    let refused = scratch
        .command(&url, &["tool", "install", "probe", "--locked", "--offline"])
        .current_dir(&second)
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(1));
    assert!(text(&refused.stderr).contains("error[SR"), "{}", text(&refused.stderr));
    assert_eq!(good(Command::new(&installed).output().unwrap()), "1.2.3 []\n");
    fs::write(
        download.join("probe-2.0.0.crate"),
        include_bytes!("fixtures/gzip/probe-2.0.0.crate"),
    )
    .unwrap();
    assert_eq!(
        finish(invoke(&second, "v2", false)),
        "2.0.0 [\"two words\", \"--flag\"]\n"
    );
    let collision = scratch
        .command(&url, &["tool", "install", "probe", "--offline"])
        .current_dir(&second)
        .output()
        .unwrap();
    assert!(
        text(&collision.stderr).contains("SR5013"),
        "{}",
        text(&collision.stderr)
    );
    assert_eq!(good(Command::new(&installed).output().unwrap()), "1.2.3 []\n");
    assert_eq!(finish(invoke(&project, "v1", true)), expected);
    fs::write(&installed, b"damaged copy").unwrap();
    assert_eq!(finish(invoke(&project, "still-valid", true)), expected);
    let refused = scratch.sr(&url, &["tool", "install", "--locked", "--offline"]);
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(fs::read(&installed).unwrap(), b"damaged copy");
    let mut permissions = fs::metadata(&artifact).unwrap().permissions();
    #[expect(
        clippy::permissions_set_readonly_false,
        reason = "the fixture damages the stored executable"
    )]
    permissions.set_readonly(false);
    fs::set_permissions(&artifact, permissions).unwrap();
    fs::write(&artifact, b"damaged tool").unwrap();
    let refused = scratch.sr(&url, &["tool", "run", "probe", "--locked", "--offline"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(text(&refused.stderr).contains("SR5081"), "{}", text(&refused.stderr));
}

/// A scheduled repair takes the earliest patched release allowed by the lock policy.
/// A yanked release, a release inside the age limit, and a newer permitted release must all lose.
#[test]
fn an_advisory_takes_the_smallest_permitted_fix() {
    let scratch = Scratch::new("advisory-update", "util = \"*\"\nalpha = \"1\"\n");
    let manifest = scratch.read("project/subrosa.toml")
        + "\n[policy.supply-chain]\nsnapshot = { source = 'advisories.gz', sha256 = 'e9f1a49561884c9027bf77ac9ca7268b844d91dc5e4ed6df36cf07cd795d71ad' }\n";
    scratch.write("project/subrosa.toml", &manifest);
    fs::write(
        scratch.0.join("project/advisories.gz"),
        include_bytes!("fixtures/advisory/affected.tar.gz"),
    )
    .unwrap();
    let release = |version: &str, yanked: bool, year: u16| {
        format!(
            r#"{{"name":"util","vers":"{version}","deps":[],"cksum":"{}","features":{{}},"yanked":{yanked},"pubtime":"{year}-01-01T00:00:00Z"}}"#,
            checksum('9')
        )
    };
    let mut index = release("0.9.0", false, 2020);
    scratch.write("registry/ut/il/util", &index);
    let run = |args: &[&str]| {
        let output = scratch.sr("registry", args);
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        text(&output.stdout)
    };
    run(&["lock"]);
    let old = scratch.read("project/subrosa.lock");
    for (version, yanked, year) in [
        ("1.0.0", true, 2020),
        ("1.0.1", false, 2099),
        ("1.1.0", false, 2020),
        ("1.2.0", false, 2020),
        ("2.0.0", false, 2020),
    ] {
        write!(index, "\n{}", release(version, yanked, year)).unwrap();
    }
    scratch.write("registry/ut/il/util", &index);
    assert_eq!(
        run(&["update", "--list"]),
        "{\"alpha\":[],\"util\":[\"RUSTSEC-2026-9999\"]}\n"
    );
    let args = ["update", "--advisory", "RUSTSEC-2026-9999"];
    run(&args);
    let expected = old.replace("util 0.9", "util 1").replace("0.9.0", "1.1.0");
    assert_eq!(scratch.read("project/subrosa.lock"), expected);
    run(&args);
    assert_eq!(scratch.read("project/subrosa.lock"), expected);
    assert_eq!(run(&["update", "--list"]), "{\"alpha\":[],\"util\":[]}\n");
}

/// If one domain refuses a grouped update, no other domain can publish its new lock.
#[test]
fn a_refused_update_keeps_each_domain_lock() {
    let scratch = Scratch::new("update-domains", "");
    scratch.write(
        "project/subrosa.toml",
        "[workspace]\nmembers = ['app', 'legacy']\n[domains.legacy]\nmembers = ['legacy']\n",
    );
    scratch.write("project/app/subrosa.toml", "[package]\nname='app'\n[deps]\nalpha='1'\n");
    scratch.write(
        "project/legacy/subrosa.toml",
        "[package]\nname='legacy'\n[deps]\nalpha='=1.0.0'\n",
    );
    let locked = scratch.sr("registry", &["lock"]);
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    let files = ["project/subrosa.lock", "project/subrosa.legacy.lock"];
    let before = files.map(|file| scratch.read(file));
    let index = scratch.read("registry/al/ph/alpha") + ALPHA_1_2;
    scratch.write("registry/al/ph/alpha", &index);
    let refused = scratch.sr("registry", &["update", "alpha", "--precise", "1.2.0"]);
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused.stderr));
    assert!(
        text(&refused.stderr).contains("subrosa.legacy.lock"),
        "{}",
        text(&refused.stderr)
    );
    assert_eq!(files.map(|file| scratch.read(file)), before);
}

/// Only an exact update admits a young transitive release after a path becomes a registry dependency.
/// A preliminary solve can refuse that release after it writes the first domain.
#[test]
fn a_precise_update_applies_across_a_source_change() {
    let scratch = Scratch::new("update-source", "");
    scratch.write("alpha/Cargo.toml", "[package]\nname='alpha'\nversion='1.1.0'\n");
    scratch.write("alpha/src/lib.rs", "");
    scratch.write("project/src/lib.rs", "");
    scratch.write(
        "project/fuzz/subrosa.toml",
        "[package]\nname='harness'\n[deps]\nparent={path='..'}\n",
    );
    let manifest = |alpha: &str| {
        let parent = "[package]\nname='parent'\nversion='1.0.0'\n";
        scratch.write(
            "project/Cargo.toml",
            &format!("{parent}[dependencies]\nalpha={alpha}\n"),
        );
        scratch.write(
            "project/subrosa.toml",
            &format!(
                "[workspace]\nmembers=['fuzz']\n[domains.fuzz]\nroot='fuzz'\nmembers=['fuzz']\n\
                 {parent}[deps]\nalpha={alpha}\n"
            ),
        );
    };
    manifest("{path='../alpha'}");
    let locked = scratch.sr("registry", &["lock"]);
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    let locks = || ["project/subrosa.lock", "project/subrosa.fuzz.lock"].map(|file| scratch.read(file));
    let before = locks();
    let index = scratch.read("registry/al/ph/alpha") + &ALPHA_1_2.replace("2026", "2099");
    scratch.write("registry/al/ph/alpha", &index);
    manifest("'=1.2.0'");
    let refused = scratch.sr("registry", &["update", "alpha"]);
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused.stderr));
    assert!(text(&refused.stderr).contains("SR6010"), "{}", text(&refused.stderr));
    assert_eq!(locks(), before);
    let updated = scratch.sr("registry", &["update", "alpha", "--precise", "1.2.0"]);
    assert_eq!(updated.status.code(), Some(0), "{}", text(&updated.stderr));
    let record = format!(
        "[package.\"alpha 1\"]\nversion = \"1.2.0\"\nsha256 = \"{}\"",
        checksum('7')
    );
    for lock in locks() {
        assert!(lock.contains(&record), "{lock}");
        assert_eq!(lock.matches("[package.\"alpha ").count(), 1, "{lock}");
    }
}

/// A version of `alpha` newer than each of the fixture in its bucket.
const ALPHA_1_2: &str = concat!(
    r#"{"name":"alpha","vers":"1.2.0","deps":[],"cksum":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa7","#,
    r#""features":{},"yanked":false,"pubtime":"2026-01-04T00:00:00Z"}"#,
    "\n"
);

/// The lock of `beta = "0.3"`: `beta 0.3.1`, the newest of its bucket, and `alpha 1.1.0`, the newest that `^1` takes.
/// Each requirement takes one record, which binds it, so the member lists no binding, and an edge names `alpha` alone.
fn locked(extra: &str, gamma: bool) -> String {
    let requires = match gamma {
        true => " { key = \"deps.beta\", version = \"^0.3\" },\n { key = \"deps.gamma\", version = \"^1\" },\n",
        false => " { key = \"deps.beta\", version = \"^0.3\" },\n",
    };
    let mut lock = format!(
        "version = \"1.0\"\n\n[options]\nduplicates = \"deny-public\"\nmin-publish-age = \"1 week\"\n\n\
         [member.app]\ndir = \"\"\nrequires.deps = [\n{requires}]\n\n\
         [package.\"alpha 1\"]\nversion = \"1.1.0\"\nsha256 = \"{}\"\n\n\
         [package.\"beta 0.3\"]\nversion = \"0.3.1\"\nsha256 = \"{}\"\ndeps = [\n \"alpha\",\n]\n",
        checksum('2'),
        checksum('5'),
    );
    lock.push_str(extra);
    lock
}

/// Contract: a resolve writes the lock in its canonical form and names each record that it added. A
/// lock whose inputs equal the request replays with no index read. Changed requirements move only necessary versions.
/// All others remain preferences. This holds despite newer releases or new packages requiring upgrades:
/// locked-version candidates decide first. Previously read index records serve later resolves.
/// With `--locked`, a needed change is SR6008, which names the changed requirement, and names a
/// requirement on another registry with its registry. With one token (`jobs = 1`), the resolve writes the same lock.
/// Catches index reads during replay, lost lock preferences, incorrect record decoding, records never
/// served, and retained torn records. Also catches one-token metadata stalls and registry names lost from
/// requirements. Oracle: the fixture and the grammar of the lock, read by hand.
#[test]
fn a_lock_replays_and_moves_only_what_changed() {
    let scratch = Scratch::new("replay", "beta = \"0.3\"\n");
    let first = scratch.sr("registry", &["lock"]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    assert_eq!(
        text(&first.stdout),
        "subrosa.lock: added alpha 1 1.1.0\nsubrosa.lock: added beta 0.3 0.3.1\n"
    );
    assert!(
        text(&first.stderr).starts_with("Wrote `subrosa.lock` in "),
        "{}",
        text(&first.stderr)
    );
    assert_eq!(scratch.read("project/subrosa.lock"), locked("", false));
    // Each file that the resolve read has its index record: `beta`, and `alpha` that its edge names. A
    // record serves in place of a parse: with the two swapped, `beta` has the versions of `alpha`, and `^0.3` takes none.
    let records: Vec<PathBuf> = (fs::read_dir(scratch.0.join("store/index-v2"))
        .into_iter()
        .flatten()
        .flatten())
    .map(|entry| entry.path())
    .collect();
    let bytes: Vec<Vec<u8>> = records.iter().map(|record| fs::read(record).unwrap()).collect();
    assert_eq!(bytes.len(), 2);
    fs::write(&records[0], &bytes[1]).unwrap();
    fs::write(&records[1], &bytes[0]).unwrap();
    fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
    let swapped = text(&scratch.sr("registry", &["lock"]).stderr);
    assert!(swapped.starts_with("error[SR6010]"), "{swapped}");
    // A torn record reads as absent, and the next parse of its file writes it again.
    fs::write(&records[0], &bytes[0][..bytes[0].len() / 2]).unwrap();
    fs::write(&records[1], &bytes[1]).unwrap();
    // With one token, the metadata service reads one index file at a time beside the solve.
    let one = scratch.sr("registry", &["lock", "--set", "jobs=1"]);
    assert_eq!(one.status.code(), Some(0), "{}", text(&one.stderr));
    assert_eq!(scratch.read("project/subrosa.lock"), locked("", false));
    assert_eq!(fs::read(&records[0]).unwrap(), bytes[0]);

    // A newer `alpha` in the bucket of the lock, then a replay with no engine state and an index that does not exist.
    let alpha = scratch.read("registry/al/ph/alpha") + ALPHA_1_2;
    scratch.write("registry/al/ph/alpha", &alpha);
    scratch.forget();
    let replay = scratch.sr("none", &["lock"]);
    assert_eq!(
        (replay.status.code(), text(&replay.stdout)),
        (Some(0), String::new()),
        "{}",
        text(&replay.stderr)
    );

    let stderr = text(&replay.stderr);
    assert!(
        stderr.starts_with("Lock unchanged in ") && stderr.ends_with(" · 2 packages\n"),
        "{stderr}"
    );

    // `gamma 1.1.0` needs `alpha 1.2`. The new requirement moves no locked version, so `gamma` takes `1.0.0`.
    let newer = (BETA_0_3_2.replace(r#""beta","vers":"0.3.2""#, r#""gamma","vers":"1.1.0""#))
        .replace("\"^1\"", "\"^1.2\"")
        .replace("a8\"", "a9\"");
    scratch.write("registry/ga/mm/gamma", &(scratch.read("registry/ga/mm/gamma") + &newer));
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\ngamma = \"1\"\n",
    );
    let changed = scratch.sr("registry", &["lock"]);
    assert_eq!(changed.status.code(), Some(0), "{}", text(&changed.stderr));
    assert_eq!(text(&changed.stdout), "subrosa.lock: added gamma 1 1.0.0\n");
    let gamma = format!(
        "\n[package.\"gamma 1\"]\nversion = \"1.0.0\"\nsha256 = \"{}\"\n",
        checksum('6')
    );
    assert_eq!(scratch.read("project/subrosa.lock"), locked(&gamma, true));

    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\ncorp = { registry = \"corp\", version = \"1\" }\n",
    );
    let refused = scratch.sr("registry", &["lock", "--locked"]);
    let stderr = text(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[SR6008]: `subrosa.lock` needs a change, and `--locked` forbids it"),
        "{stderr}"
    );
    assert!(
        stderr.contains("changed: `app`: no longer { key = \"deps.gamma\", version = \"^1\" }"),
        "{stderr}"
    );
    // A requirement on another registry names it, as the manifest does.
    assert!(
        stderr.contains("changed: `app`: { key = \"deps.corp\", version = \"^1\", registry = \"corp\" }"),
        "{stderr}"
    );
}

/// Contract: two resolves of one workspace at once both write the lock. Each waits for the lock
/// of the workspace, and a lock file that the other resolve wrote with the same bytes is its own commit. Catches a busy
/// workspace lock that fails at once (SR6009 "operation would block", two first builds at once on Windows),
/// and a commit that refuses the same bytes from another process. Oracle: the test holds the lock of the workspace
/// until each resolve stages its lock beside `subrosa.lock` as `subrosa.lock.<process>.<n>`, so each one reaches the
/// lock. The expected lock and records are those of `a_lock_replays_and_moves_only_what_changed`.
#[test]
fn two_resolves_of_one_workspace_at_once_both_write_the_lock() {
    let scratch = Scratch::new("at-once", "beta = \"0.3\"\n");
    // A first resolve makes the state directory of the workspace and its lock file.
    assert_eq!(scratch.sr("registry", &["lock"]).status.code(), Some(0));
    fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
    let state = (fs::read_dir(scratch.0.join("store/state")).unwrap().flatten())
        .map(|entry| entry.path().join("subrosa.lock"))
        .find(|lock| lock.is_file())
        .unwrap();
    let held = subrosa::sys::fs::lock_file(&state).unwrap();
    let piped = std::process::Stdio::piped;
    let mut resolves: Vec<reaped::Reaped> = (0..2)
        .map(|_| {
            let mut command = scratch.command("registry", &["lock"]);
            reaped::Reaped(Some(command.stdout(piped()).stderr(piped()).spawn().unwrap()))
        })
        .collect();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    for resolve in &mut resolves {
        let resolve = resolve.0.as_mut().unwrap();
        let staged = format!("subrosa.lock.{}.", resolve.id());
        let project = scratch.0.join("project");
        let has_staged = || {
            (fs::read_dir(&project).unwrap().flatten())
                .any(|entry| entry.file_name().to_string_lossy().starts_with(&staged))
        };
        while !has_staged() && resolve.try_wait().unwrap().is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "the resolve does not stage its lock"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    drop(held);
    for mut resolve in resolves {
        let output = resolve.0.take().unwrap().wait_with_output().unwrap();
        assert_eq!(
            (output.status.code(), text(&output.stdout)),
            (
                Some(0),
                "subrosa.lock: added alpha 1 1.1.0\nsubrosa.lock: added beta 0.3 0.3.1\n".to_owned()
            ),
            "{}",
            text(&output.stderr)
        );
    }
    assert_eq!(scratch.read("project/subrosa.lock"), locked("", false));
}

/// A local sparse origin serving `registry` files with content ETags. Matching `if-none-match` gets 304. Clients
/// requesting gzip receive compressed `beta`. `go/ne/gone`, `ba/nn/banned`, and `do/wn/down` answer 410, 451, and
/// 503, and each other path 404.
fn sparse(registry: PathBuf) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    held(registry, std::sync::Arc::default())
}

/// The origin of [`sparse`], which first holds each answer that `hold` holds.
fn held(registry: PathBuf, hold: std::sync::Arc<Hold>) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::hash::{DefaultHasher, Hash, Hasher};
    origin::origin(move |asked| {
        hold.wait(asked);
        let path = &asked.path;
        let file = fs::read(registry.join(path.trim_start_matches('/'))).ok();
        let tag = file.as_ref().map(|bytes| {
            let mut hasher = DefaultHasher::new();
            bytes.hash(&mut hasher);
            format!("\"{:x}\"", hasher.finish())
        });
        let mut fields: Vec<(String, String)> = tag.iter().map(|tag| ("etag".to_owned(), tag.clone())).collect();
        let (status, body) = match (path.rsplit('/').next(), file) {
            (Some("gone"), _) => (410, Vec::new()),
            (Some("banned"), _) => (451, Vec::new()),
            (Some("down"), _) => (503, Vec::new()),
            (_, None) => (404, Vec::new()),
            _ if asked.condition.is_some() && asked.condition == tag => (304, Vec::new()),
            (Some("beta"), Some(bytes)) if asked.gzip => {
                fields.push(("content-encoding".to_owned(), "gzip".to_owned()));
                (200, stored_gzip(&bytes))
            }
            (_, Some(bytes)) => (200, bytes),
        };
        (status, fields, body)
    })
}

/// `bytes` as one gzip member of stored deflate blocks of seven bytes (RFC 1951 §3.2.4, RFC 1952).
fn stored_gzip(bytes: &[u8]) -> Vec<u8> {
    let mut member = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    let chunks: Vec<&[u8]> = bytes.chunks(7).collect();
    for (at, chunk) in chunks.iter().enumerate() {
        let length = u16::try_from(chunk.len()).unwrap();
        member.push(u8::from(at + 1 == chunks.len()));
        member.extend_from_slice(&length.to_le_bytes());
        member.extend_from_slice(&(!length).to_le_bytes());
        member.extend_from_slice(chunk);
    }
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    member.extend_from_slice(&(!crc).to_le_bytes());
    member.extend_from_slice(&u32::try_from(bytes.len()).unwrap().to_le_bytes());
    member
}

/// Contract: offline, subrosa sends no request. Resolution uses previously fetched index copies through their notes.
/// Writes the same lock as network resolution. An index file that the store does not hold is SR7007, which names its
/// URL, and never a package with no version (SR6010). Locked versions absent from cached index copies, such as older
/// copies, cause SR7007 rather than SR6018. The lock retains them. The flag `--offline`, the variable `SUBROSA_OFFLINE`,
/// and the machine key `offline` are one setting, which takes `true` or `false`. Catches offline requests, unused
/// offline notes, absent copies treated as empty packages, and stale copies treated as removed versions. Also catches
/// locked versions changing offline. Oracle: the lock of the resolve with the network, the log of the origin, and the
/// codes of the surface table, read by hand.
#[test]
fn an_offline_resolve_reads_the_copies_in_the_store_and_sends_no_request() {
    let scratch = Scratch::new("offline", "beta = \"0.3\"\n");
    let (url, log) = sparse(scratch.0.join("registry"));
    let requests = || origin::taken(&log);
    let fresh = |args: &[&str], env: &[(&str, &str)]| {
        fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap_or_default();
        fs::remove_dir_all(scratch.0.join("store/state")).unwrap_or_default();
        scratch.sr_with(&url, args, env)
    };
    let manifest = |deps: &str| {
        scratch.write(
            "project/subrosa.toml",
            &format!("[package]\nname = \"app\"\n\n[deps]\n{deps}"),
        )
    };
    let online = fresh(&["lock"], &[]);
    assert_eq!(online.status.code(), Some(0), "{}", text(&online.stderr));
    assert_eq!(requests().len(), 3);
    for (args, env) in [
        (&["lock", "--offline"][..], &[][..]),
        (&["lock"], &[("SUBROSA_OFFLINE", "true")]),
    ] {
        let offline = fresh(args, env);
        assert_eq!(offline.status.code(), Some(0), "{}", text(&offline.stderr));
        assert_eq!(scratch.read("project/subrosa.lock"), locked("", false));
        assert_eq!(requests(), Vec::<String>::new());
    }
    manifest("beta = \"0.3\"\ngamma = \"1\"\n");
    let missing = text(&fresh(&["lock", "--offline"], &[]).stderr);
    let first = format!(
        "error[SR7007]: cannot fetch `{url}/ga/mm/gamma`: subrosa runs offline, and the store does not hold it\n"
    );
    assert!(missing.starts_with(&first), "{missing}");
    assert_eq!(requests(), Vec::<String>::new());
    // A second store locks `alpha 1.2.0`, which the copy of the index file of `alpha` in the first store does not list.
    manifest("beta = \"0.3\"\n");
    scratch.write(
        "registry/al/ph/alpha",
        &(scratch.read("registry/al/ph/alpha") + ALPHA_1_2),
    );
    let other = format!("store={}", scratch.0.join("other").display());
    let newer = fresh(&["lock", "--set", &other], &[]);
    assert_eq!(newer.status.code(), Some(0), "{}", text(&newer.stderr));
    let lock = scratch.read("project/subrosa.lock");
    assert!(lock.contains("version = \"1.2.0\""), "{lock}");
    requests();
    manifest("alpha = \"1\"\nbeta = \"0.3\"\n");
    let old = text(&scratch.sr(&url, &["lock", "--offline"]).stderr);
    let first = "error[SR7007]: `alpha 1.2.0` of `subrosa.lock` is not in the copy of the index of `crates-io` that the store \
                 holds, and subrosa runs offline\n";
    assert!(old.starts_with(first), "{old}");
    assert_eq!(scratch.read("project/subrosa.lock"), lock);
    assert_eq!(requests(), Vec::<String>::new());
    let wrong = text(&scratch.sr(&url, &["lock", "--set", "offline=yes"]).stderr);
    assert!(
        wrong.starts_with("error[SR1016]: `offline` takes `true` or `false`, not `yes`\n"),
        "{wrong}"
    );
}

/// Contract: a resolve reads a sparse index at a URL as it reads one in a directory, and writes the same lock.
/// The client asks for gzip and inflates a body that comes as gzip. Each file gets one request with its latest
/// fetched ETag. Unchanged files return 304 and reuse stored records. A changed file comes again. 404, 410, and 451
/// are a package with no version, so its requirement is a conflict (SR6010). A 503 fails the resolve (SR7004), and an
/// origin with no `config.json` is SR6006, never a conflict. Catches unconditional requests, ignored 304 responses,
/// notes serving changed files, and uninflated gzip bodies. Catches 410/451 treated as failures, 503 treated as no
/// versions, and non-sparse indexes treated as empty packages. Oracle: fixture, directory-index lock, origin log, and
/// hand-read Cargo sparse-protocol statuses. The optional trace names each metadata wait, fetch, and cold
/// preparation. Literal stage names catch missing or misattributed spans.
/// The first request must ignore an older index format's validator and preserve it for that reader.
#[test]
fn a_resolve_fetches_each_file_of_a_sparse_index_once() {
    let scratch = Scratch::new("sparse", "beta = \"0.3\"\n");
    let (url, log) = sparse(scratch.0.join("registry"));
    let requests = || origin::taken(&log);
    let fresh = |index: &str| {
        fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap_or_default();
        fs::remove_dir_all(scratch.0.join("store/state")).unwrap_or_default();
        scratch.sr(index, &["lock"])
    };
    // Seed a sealed v1 validator. Its URL is still current, but its parsed record cannot answer a 304.
    let key = format!("index-v1 {url}/be/ta/beta");
    let notes = scratch.0.join("store/fetches-v1");
    fs::create_dir_all(&notes).unwrap();
    let old = notes.join(subrosa::digest::B3::of(key.as_bytes()).hex().digits(32));
    let mut note = key.into_bytes();
    note.extend_from_slice(&[0; 32]);
    note.extend_from_slice(br#"t"previous""#);
    note.extend_from_slice(subrosa::digest::B3::of(&note).as_bytes());
    fs::write(&old, &note).unwrap();
    let trace = scratch.0.join("metadata.json");
    let first = scratch.sr(&url, &["--trace", trace.to_str().unwrap(), "lock"]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    assert_eq!(scratch.read("project/subrosa.lock"), locked("", false));
    assert_eq!(requests(), ["/al/ph/alpha 200", "/be/ta/beta 200", "/config.json 200"]);
    assert_eq!(fs::read(old).unwrap(), note);
    // The trace identifies both waits and both network reads. Each cold read prepares its parsed cache record.
    // The literal names below catch an absent stage or a stage attributed to the wrong package.
    let bytes = fs::read(&trace).unwrap();
    let mut reader = subrosa::format::json::Reader::new(&bytes).unwrap();
    use subrosa::format::json::Event;
    assert_eq!(reader.next_event().unwrap(), Some(Event::ArrayStart));
    let mut stages = std::collections::BTreeSet::new();
    while reader.next_event().unwrap() == Some(Event::ObjectStart) {
        let (mut category, mut name) = (String::new(), String::new());
        while let Some(Event::Key(key)) = reader.next_event().unwrap() {
            match key.decode().as_ref() {
                "cat" => category = reader.next_string().unwrap(),
                "name" => name = reader.next_string().unwrap(),
                _ => reader.skip_value().unwrap(),
            }
        }
        if ["metadata wait", "metadata fetch", "metadata parse"].contains(&category.as_str()) {
            stages.insert((category, name.trim_start_matches(&url).to_owned()));
        }
    }
    assert_eq!(reader.next_event().unwrap(), None);
    assert_eq!(
        stages.into_iter().collect::<Vec<_>>(),
        [
            ("metadata fetch", "/al/ph/alpha"),
            ("metadata fetch", "/be/ta/beta"),
            ("metadata parse", "/al/ph/alpha"),
            ("metadata parse", "/be/ta/beta"),
            ("metadata wait", "alpha"),
            ("metadata wait", "beta"),
        ]
        .map(|(category, name)| (category.to_owned(), name.to_owned()))
    );
    let again = fresh(&url);
    assert_eq!(again.status.code(), Some(0), "{}", text(&again.stderr));
    assert_eq!(scratch.read("project/subrosa.lock"), locked("", false));
    assert_eq!(
        requests(),
        ["/al/ph/alpha? 304", "/be/ta/beta? 304", "/config.json 200"]
    );
    scratch.write(
        "registry/al/ph/alpha",
        &(scratch.read("registry/al/ph/alpha") + ALPHA_1_2),
    );
    let changed = fresh(&url);
    assert_eq!(changed.status.code(), Some(0), "{}", text(&changed.stderr));
    let newer = locked("", false).replace(
        &format!("version = \"1.1.0\"\nsha256 = \"{}\"", checksum('2')),
        &format!("version = \"1.2.0\"\nsha256 = \"{}\"", checksum('7')),
    );
    assert_eq!(scratch.read("project/subrosa.lock"), newer);
    assert_eq!(
        requests(),
        ["/al/ph/alpha? 200", "/be/ta/beta? 304", "/config.json 200"]
    );
    let code = |deps: &str| {
        scratch.write(
            "project/subrosa.toml",
            &format!("[package]\nname = \"app\"\n\n[deps]\n{deps}"),
        );
        let stderr = text(&fresh(&url).stderr);
        stderr.lines().next().unwrap_or_default().to_owned()
    };
    for absent in ["nope", "gone", "banned"] {
        let first = code(&format!("{absent} = \"1\"\n"));
        assert!(first.starts_with("error[SR6010]"), "{absent}: {first}");
    }
    assert_eq!(
        code("down = \"1\"\n"),
        format!(
            "error[SR7004]: cannot fetch `{url}/do/wn/down`: {} answered 503",
            url.trim_start_matches("http://")
        )
    );
    fs::remove_file(scratch.0.join("registry/config.json")).unwrap();
    assert_eq!(
        code("beta = \"0.3\"\n"),
        format!("error[SR6006]: the registry `crates-io` serves no sparse index at `{url}`")
    );
}

/// Contract: an inactive weak dependency reads no metadata, even when its origin would answer 503.
/// Catches an eager weak read. Oracle: the literal alpha and beta lock and the exact origin request log.
#[test]
fn an_inactive_weak_dependency_reads_no_metadata() {
    let scratch = Scratch::new("inactive-weak", "beta = \"0.3\"\n");
    let beta = scratch.read("registry/be/ta/beta");
    let beta = beta.lines().find(|line| line.contains(r#""vers":"0.3.1""#)).unwrap();
    let edge = r#"{"name":"down","req":"^1","features":[],"optional":true,"default_features":false}"#;
    let beta = beta
        .replacen(r#""deps":["#, &format!(r#""deps":[{edge},"#), 1)
        .replace(r#""features":{}"#, r#""features":{"default":["down?/std"]}"#);
    scratch.write("registry/be/ta/beta", &beta);
    let (url, log) = sparse(scratch.0.join("registry"));
    let output = scratch.sr(&url, &["lock"]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(scratch.read("project/subrosa.lock"), locked("", false));
    assert_eq!(
        origin::taken(&log),
        ["/al/ph/alpha 200", "/be/ta/beta 200", "/config.json 200"]
    );
}

/// The answer of one path that an origin holds: until the test lets it go, or until the client asks for nothing for a
/// time. So a client that still asks for other paths, also slowly on a loaded host, is never late.
#[derive(Default)]
struct Hold {
    state: std::sync::Mutex<Held>,
    changed: std::sync::Condvar,
}

/// What a [`Hold`] holds, and what the origin saw.
#[derive(Default)]
struct Held {
    path: String,
    /// The requests of the path that came.
    asked: usize,
    /// Whether the origin holds the next request of the path.
    armed: bool,
    /// The longest time with no request of the client while the origin holds the path.
    most: std::time::Duration,
    /// When the client asked for a path last.
    last: Option<std::time::Instant>,
    /// The client closed the connection of the request while the origin held it.
    closed: bool,
    released: bool,
    /// The hold ended at its time, before the test let it go: the client asked for nothing for `most`.
    late: bool,
}

impl Hold {
    /// Holds the next request of `path` until the client asks for nothing for `most`.
    fn arm(&self, path: &str, most: std::time::Duration) {
        *self.state.lock().unwrap() = Held {
            path: path.to_owned(),
            armed: true,
            most,
            ..Held::default()
        };
    }

    /// Holds `asked` while the hold names its path, and notes when the client closes its connection.
    fn wait(&self, asked: &origin::Asked) {
        use std::{io::ErrorKind, time::Instant};
        let mut held = self.state.lock().unwrap();
        held.last = Some(Instant::now());
        if held.path != asked.path {
            return;
        }
        held.asked += 1;
        if !std::mem::take(&mut held.armed) {
            return;
        }
        asked
            .stream
            .set_read_timeout(Some(std::time::Duration::from_millis(10)))
            .unwrap();
        while !held.released {
            if held.last.is_some_and(|last| last.elapsed() >= held.most) {
                held.late = true;
                break;
            }
            drop(held);
            let closed = match asked.stream.peek(&mut [0]) {
                Ok(read) => read == 0,
                Err(error) => !matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
            };
            if closed {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            held = self.state.lock().unwrap();
            if closed && !held.closed {
                held.closed = true;
                self.changed.notify_all();
            }
        }
        asked.stream.set_read_timeout(None).unwrap();
    }

    /// Whether `seen` holds of what the origin saw within 30 s.
    fn saw(&self, seen: impl Fn(&Held) -> bool) -> bool {
        let held = self.state.lock().unwrap();
        let (held, _) = (self.changed)
            .wait_timeout_while(held, std::time::Duration::from_secs(30), |held| !seen(held))
            .unwrap();
        seen(&held)
    }

    fn release(&self) {
        self.state.lock().unwrap().released = true;
        self.changed.notify_all();
    }
}

/// Contract: a fresh local compiler reads no dist and writes no published toolchain record.
/// Its release bounds the solve. An update keeps an existing published pin while a local override exists.
/// Catches a dist lookup for an unrelated compiler, an unbounded local solve, and an update that replaces a held pin.
/// Oracle: the fixture lock, the unreachable dist, and the literal published record below.
#[test]
fn a_local_compiler_locks_and_updates_without_the_dist() {
    let scratch = Scratch::new("local-compiler", "beta = \"0.3\"\n");
    let too_new = ALPHA_1_2.replace("\"yanked\":false", "\"yanked\":false,\"rust_version\":\"999.0\"");
    scratch.write(
        "registry/al/ph/alpha",
        &(scratch.read("registry/al/ph/alpha") + &too_new),
    );
    let dir = scratch.0.join("registry");
    let (url, log) = origin::origin(
        move |asked| match fs::read(dir.join(asked.path.trim_start_matches('/'))) {
            Ok(bytes) => (200, Vec::new(), bytes),
            Err(_) => (404, Vec::new(), Vec::new()),
        },
    );
    // An update can validate the held lock before its new solve. Both passes use the same index paths.
    let requests = || {
        let mut paths = origin::taken(&log);
        paths.dedup();
        paths
    };
    let compiler = format!("toolchains.stable={}", pinned::sysroot());
    let dist = format!("dist={url}/dist");
    let run = |verb| scratch.sr(&url, &["--set", &compiler, "--set", &dist, verb]);
    let expected = locked("", false);
    let first = run("lock");
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    assert_eq!(scratch.read("project/subrosa.lock"), expected);
    assert_eq!(requests(), ["/al/ph/alpha 200", "/be/ta/beta 200", "/config.json 200"]);
    scratch.forget();
    let updated = run("update");
    assert_eq!(
        (updated.status.code(), text(&updated.stdout)),
        (Some(0), String::new()),
        "{}",
        text(&updated.stderr)
    );
    assert_eq!(scratch.read("project/subrosa.lock"), expected);
    assert_eq!(requests(), ["/al/ph/alpha 200", "/be/ta/beta 200", "/config.json 200"]);
    let published = concat!(
        "[toolchain.build]\nchannel = \"stable\"\nrelease = \"1.99.1\"\ndate = \"2026-10-15\"\n",
        "commit = \"7df81381d027710708209f36b98d11b1c88f8d2e\"\n",
        "manifest = \"sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc\"\n",
    );
    let held = expected.replacen("\n[member.", &format!("\n{published}\n[member."), 1);
    scratch.write("project/subrosa.lock", &held);
    scratch.forget();
    let updated = run("update");
    assert_eq!(
        (updated.status.code(), text(&updated.stdout)),
        (Some(0), String::new()),
        "{}",
        text(&updated.stderr)
    );
    assert_eq!(scratch.read("project/subrosa.lock"), held);
    assert_eq!(requests(), ["/al/ph/alpha 200", "/be/ta/beta 200", "/config.json 200"]);
}

/// Contract: guesses follow features from each edge, also after a record arrives.
/// The origin holds `alpha` until the feature closure arrives. It holds `zeta` until `gamma` arrives.
/// Catches required-only guesses, lost features from another edge, and a frozen answer that never expands again.
/// Oracle: this graph, the package records below, and the request log. The hold deadline guards a deadlock.
#[test]
fn a_resolve_guesses_the_features_that_each_edge_enables() {
    use std::{
        collections::BTreeSet,
        sync::{Arc, Mutex},
        time::Duration,
    };
    let scratch = Scratch::new(
        "feature-guesses",
        "alpha = \"1\"\nbeta = { version = \"1\", features = [\"one\"], default-features = false }\nbeta2 = { package = \"beta\", version = \"1\", features = [\"three\"], default-features = false }\nzeta = \"1\"\n",
    );
    let edge = |name: &str, optional: bool, features: &str| {
        format!(
            r#"{{"name":"{name}","req":"^1","features":{features},"optional":{optional},"default_features":false,"target":null,"kind":"normal"}}"#,
        )
    };
    let beta = [
        edge("gamma", true, "[]"),
        edge("delta", true, "[]"),
        edge("epsilon", true, "[]"),
        edge("theta", true, "[]"),
    ]
    .join(",");
    let gamma = edge("eta", true, "[]");
    let zeta = [edge("beta", false, r#"["two"]"#), edge("iota", true, "[]")].join(",");
    let rows = [
        ("alpha", "al/ph/alpha", "", "{}"),
        (
            "beta",
            "be/ta/beta",
            beta.as_str(),
            r#"{"one":["dep:gamma","gamma/extra"],"gamma":["dep:delta"],"two":["dep:epsilon"],"three":["dep:theta"]}"#,
        ),
        ("delta", "de/lt/delta", "", "{}"),
        ("epsilon", "ep/si/epsilon", "", "{}"),
        ("eta", "3/e/eta", "", "{}"),
        ("gamma", "ga/mm/gamma", gamma.as_str(), r#"{"extra":["dep:eta"]}"#),
        ("iota", "io/ta/iota", "", "{}"),
        ("theta", "th/et/theta", "", "{}"),
        ("zeta", "ze/ta/zeta", zeta.as_str(), r#"{"default":["dep:iota"]}"#),
    ];
    for (name, path, deps, features) in rows {
        scratch.write(
            &format!("registry/{path}"),
            &format!(
                r#"{{"name":"{name}","vers":"1.0.0","deps":[{deps}],"cksum":"{}","features":{features},"yanked":false,"pubtime":"2020-01-01T00:00:00Z"}}"#,
                "0".repeat(64),
            ),
        );
    }
    let (alpha, zeta) = (Arc::new(Hold::default()), Arc::new(Hold::default()));
    alpha.arm("/al/ph/alpha", Duration::from_secs(20));
    zeta.arm("/ze/ta/zeta", Duration::from_secs(20));
    let paths = [
        "/de/lt/delta",
        "/ep/si/epsilon",
        "/3/e/eta",
        "/io/ta/iota",
        "/th/et/theta",
    ];
    let seen = Arc::new(Mutex::new(BTreeSet::new()));
    let (held, later, observed) = (Arc::clone(&alpha), Arc::clone(&zeta), Arc::clone(&seen));
    let dir = scratch.0.join("registry");
    let (url, log) = origin::origin(move |asked| {
        if asked.path == "/ga/mm/gamma" {
            later.release();
        }
        if paths.contains(&asked.path.as_str()) {
            let mut seen = observed.lock().unwrap();
            seen.insert(asked.path.clone());
            if paths.iter().all(|path| seen.contains(*path)) {
                held.release();
            }
        }
        held.wait(asked);
        later.wait(asked);
        match fs::read(dir.join(asked.path.trim_start_matches('/'))) {
            Ok(bytes) => (200, Vec::new(), bytes),
            Err(_) => (404, Vec::new(), Vec::new()),
        }
    });
    let locked = scratch.sr(&url, &["lock"]);
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    assert!(
        !alpha.state.lock().unwrap().late,
        "the feature closure waited for the solve"
    );
    assert!(!zeta.state.lock().unwrap().late, "the guess of gamma never arrived");
    assert_eq!(alpha.state.lock().unwrap().asked, 1);
    assert_eq!(zeta.state.lock().unwrap().asked, 1);
    assert_eq!(*seen.lock().unwrap(), paths.map(str::to_owned).into_iter().collect());
    let records = [
        ("alpha", &[][..]),
        ("beta", &["delta", "epsilon", "gamma", "theta"][..]),
        ("delta", &[][..]),
        ("epsilon", &[][..]),
        ("eta", &[][..]),
        ("gamma", &["eta"][..]),
        ("iota", &[][..]),
        ("theta", &[][..]),
        ("zeta", &["beta", "iota"][..]),
    ];
    let mut expected = String::new();
    for (name, deps) in records {
        writeln!(
            expected,
            "[package.\"{name} 1\"]\nversion = \"1.0.0\"\nsha256 = \"{}\"",
            "0".repeat(64)
        )
        .unwrap();
        if !deps.is_empty() {
            expected.push_str("deps = [\n");
            for dep in deps {
                writeln!(expected, " \"{dep}\",").unwrap();
            }
            expected.push_str("]\n");
        }
        expected.push('\n');
    }
    let lock = scratch.read("project/subrosa.lock");
    let start = lock.find("[package.").unwrap();
    assert_eq!(
        lock.get(start..).unwrap(),
        expected.trim_end_matches('\n').to_owned() + "\n"
    );
    let mut requested: Vec<String> = rows.iter().map(|(_, path, _, _)| format!("/{path} 200")).collect();
    requested.push("/config.json 200".to_owned());
    requested.sort();
    assert_eq!(origin::taken(&log), requested);
}

/// Contract: a wanted key frees a guess slot, and a deferred guess then starts.
/// `beta` seeds one held read and a chain. The chain fills all 256 slots.
/// `p253` names a frozen answer, queues `p254`, then defers `theta` and `zeta`.
/// The request of `p254` proves that the budget fills before `alpha` returns.
/// The origin holds `aaaa` until `theta` arrives. The solve must free a slot before it can read `aaaa`.
/// Catches discarded deferred guesses and a wanted key that never resumes them.
/// Oracle: this graph and its exact package records. The hold deadlines guard a deadlock.
#[test]
fn a_resolve_resumes_guesses_after_the_budget_fills() {
    use std::{sync::Arc, time::Duration};
    let scratch = Scratch::new("guess-budget", "alpha = \"1\"\nbeta = \"1\"\n");
    let chain: Vec<String> = (0..255).map(|at| format!("p{at:03}")).collect();
    let edge = |name: &str| {
        format!(
            r#"{{"name":"{name}","req":"^1","features":[],"optional":false,"default_features":false,"target":null,"kind":"normal"}}"#,
        )
    };
    let checksum = "0".repeat(64);
    let write = |name: &str, path: &str, deps: &str| {
        scratch.write(
            &format!("registry/{path}"),
            &format!(
                r#"{{"name":"{name}","vers":"1.0.0","deps":[{deps}],"cksum":"{checksum}","features":{{}},"yanked":false,"pubtime":"2020-01-01T00:00:00Z"}}"#,
            ),
        );
    };
    let mut records = vec![
        ("aaaa".to_owned(), Vec::new()),
        ("alpha".to_owned(), Vec::new()),
        ("beta".to_owned(), vec!["aaaa".to_owned(), "p000".to_owned()]),
    ];
    for (at, name) in chain.iter().enumerate() {
        let mut deps: Vec<String> = chain.get(at + 1).into_iter().cloned().collect();
        if at == 253 {
            deps.insert(0, "beta".to_owned());
            deps.extend(["theta".to_owned(), "zeta".to_owned()]);
        }
        records.push((name.clone(), deps));
    }
    records.extend([("theta".to_owned(), Vec::new()), ("zeta".to_owned(), Vec::new())]);
    let mut expected = String::new();
    for (name, deps) in records {
        let path = format!("{}/{}/{name}", name.get(..2).unwrap(), name.get(2..4).unwrap());
        write(
            &name,
            &path,
            &deps.iter().map(|name| edge(name)).collect::<Vec<_>>().join(","),
        );
        writeln!(
            expected,
            "[package.\"{name} 1\"]\nversion = \"1.0.0\"\nsha256 = \"{checksum}\""
        )
        .unwrap();
        if !deps.is_empty() {
            expected.push_str("deps = [\n");
            for dep in deps {
                writeln!(expected, " \"{dep}\",").unwrap();
            }
            expected.push_str("]\n");
        }
        expected.push('\n');
    }
    let (alpha, leaf) = (Arc::new(Hold::default()), Arc::new(Hold::default()));
    alpha.arm("/al/ph/alpha", Duration::from_secs(20));
    leaf.arm("/aa/aa/aaaa", Duration::from_secs(20));
    let (held, waiting) = (Arc::clone(&alpha), Arc::clone(&leaf));
    let dir = scratch.0.join("registry");
    let (url, log) = origin::origin(move |asked| {
        if asked.path == "/p2/54/p254" {
            held.release();
        }
        if asked.path == "/th/et/theta" {
            waiting.release();
        }
        held.wait(asked);
        waiting.wait(asked);
        match fs::read(dir.join(asked.path.trim_start_matches('/'))) {
            Ok(bytes) => (200, Vec::new(), bytes),
            Err(_) => (404, Vec::new(), Vec::new()),
        }
    });
    let locked = scratch.sr(&url, &["lock"]);
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    assert!(
        !alpha.state.lock().unwrap().late,
        "the initial guesses never fill the budget"
    );
    assert!(!leaf.state.lock().unwrap().late, "the deferred guess never resumes");
    let lock = scratch.read("project/subrosa.lock");
    assert_eq!(
        lock.get(lock.find("[package.").unwrap()..).unwrap(),
        expected.trim_end().to_owned() + "\n"
    );
    let mut requested: Vec<String> = chain
        .iter()
        .map(|name| format!("/{}/{}/{name} 200", name.get(..2).unwrap(), name.get(2..4).unwrap()))
        .collect();
    requested.extend(
        [
            "/aa/aa/aaaa 200",
            "/al/ph/alpha 200",
            "/be/ta/beta 200",
            "/config.json 200",
            "/th/et/theta 200",
            "/ze/ta/zeta 200",
        ]
        .map(str::to_owned),
    );
    requested.sort();
    assert_eq!(origin::taken(&log), requested);
}

/// Contract: a resolve waits only for the index files that its solves read. The
/// lock prefers `gamma`, which the manifest no longer names, so the solve guesses `gamma` at once and never reads it.
/// The origin holds that answer, and `sr lock` writes the exact lock, closes the request, and ends first. A registry
/// with no credential provider asks for its index files with no wait for its `config.json`. Later solves reuse earlier
/// reads in the same operation without second requests. `msrv` needs `gamma` through `beta 0.3.1`. `default` retains
/// `beta 0.3.2`, requiring newer rustc. A cache write that fails changes no lock, and a later resolve writes the
/// records. Catches serial reads, index requests that wait for a `config.json` that gives no token, solves cancelling
/// reusable reads, and cache-write failures failing locks or preventing later writes. Oracle: the fixture and the
/// grammar of the lock, read by hand, and the log of the origin. A deadline of 30 s guards against a deadlock and
/// measures nothing.
#[test]
fn a_resolve_waits_only_for_the_index_files_that_its_solves_read() {
    use std::{sync::Arc, time::Duration};
    let scratch = Scratch::new("pending", "beta = \"0.3\"\ngamma = \"1\"\n");
    let hold = Arc::new(Hold::default());
    let (url, log) = held(scratch.0.join("registry"), Arc::clone(&hold));
    let first = scratch.sr(&url, &["lock"]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    let gamma = format!(
        "\n[package.\"gamma 1\"]\nversion = \"1.0.0\"\nsha256 = \"{}\"\n",
        checksum('6')
    );
    let preferred = scratch.read("project/subrosa.lock");
    assert_eq!(preferred, locked(&gamma, true));
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\n",
    );
    scratch.write("project/subrosa.lock", &preferred);
    origin::taken(&log);
    hold.arm("/ga/mm/gamma", Duration::from_secs(30));
    let unread = scratch.sr(&url, &["lock"]);
    assert_eq!(
        (unread.status.code(), text(&unread.stdout)),
        (Some(0), "subrosa.lock: removed gamma 1 1.0.0\n".to_owned()),
        "{}",
        text(&unread.stderr)
    );
    assert_eq!(scratch.read("project/subrosa.lock"), locked("", false));
    assert!(hold.saw(|held| held.closed), "the request of `gamma` stays open");
    assert!(!hold.state.lock().unwrap().late, "`sr lock` waited for `gamma`");
    hold.release();
    // The origin logs the released answer when it writes it, so the next log starts after that line.
    let logged = |path: &str| log.lock().unwrap().iter().any(|line| line.starts_with(path));
    let settled = |path: &str| {
        for _ in 0..3000 {
            if logged(path) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        origin::taken(&log);
    };
    settled("/ga/mm/gamma");
    // A registry with no credential provider asks for the index file of `beta` while the origin holds its
    // `config.json`. The origin lets `config.json` go once it has that request.
    fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
    hold.arm("/config.json", Duration::from_secs(30));
    let release = {
        let (hold, log) = (Arc::clone(&hold), Arc::clone(&log));
        std::thread::spawn(move || {
            let asked = || log.lock().unwrap().iter().any(|line| line.starts_with("/be/ta/beta"));
            for _ in 0..3000 {
                if asked() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            hold.release();
        })
    };
    let unconfigured = scratch.sr(&url, &["lock"]);
    release.join().unwrap();
    assert_eq!(unconfigured.status.code(), Some(0), "{}", text(&unconfigured.stderr));
    assert!(!hold.state.lock().unwrap().late, "`beta` waited for `config.json`");
    settled("/config.json");

    // `beta 0.3.1` needs `gamma`, and `beta 0.3.2` needs rustc 1.90. The answer of `gamma` comes 500 ms late, after
    // `default` ended, and the `msrv` solve takes the read that `default` started.
    let beta = scratch.read("registry/be/ta/beta");
    let mut lines = beta.lines();
    let (old, taken) = (lines.next().unwrap(), lines.next().unwrap());
    let edge = r#"{"name":"gamma","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}"#;
    let needs = taken.replace(r#""kind":"normal"}]"#, &format!(r#""kind":"normal"}},{edge}]"#));
    let newest = BETA_0_3_2.replace("\"features\":{}", "\"features\":{},\"rust_version\":\"1.90\"");
    scratch.write("registry/be/ta/beta", &format!("{old}\n{needs}\n{newest}"));
    let manifest = |deps: &str| format!("[package]\nname = \"app\"\nrust-version = \"1.80\"\n\n[deps]\n{deps}");
    scratch.write("project/subrosa.toml", &manifest("beta = \"0.3\"\ngamma = \"1\"\n"));
    fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
    let both = scratch.sr(&url, &["lock"]);
    assert_eq!(both.status.code(), Some(0), "{}", text(&both.stderr));
    origin::taken(&log);
    scratch.write("project/subrosa.toml", &manifest("beta = \"0.3\"\n"));
    hold.arm("/ga/mm/gamma", Duration::from_millis(500));
    let later = scratch.sr(&url, &["lock"]);
    assert_eq!(later.status.code(), Some(0), "{}", text(&later.stderr));
    assert_eq!(hold.state.lock().unwrap().asked, 1);
    assert_eq!(
        origin::taken(&log),
        [
            "/al/ph/alpha? 304",
            "/be/ta/beta? 304",
            "/config.json 200",
            "/ga/mm/gamma? 304"
        ]
    );
    let msrv = format!(
        "version = \"1.0\"\n\n[options]\nduplicates = \"deny-public\"\nmin-publish-age = \"1 week\"\n\n\
         [member.app]\ndir = \"\"\nrust-version = \"1.80.0\"\nrequires.deps = [\n {{ key = \"deps.beta\", version = \
         \"^0.3\" }},\n]\n\n\
         [package.\"alpha 1\"]\nversion = \"1.1.0\"\nsha256 = \"{}\"\n\n\
         [package.\"beta 0.3\"]\nversion = \"0.3.2\"\nsha256 = \"{}\"\ndeps = [\n \"alpha\",\n]\n\n\
         [solution.\"msrv 1.80.0\"]\n\n\
         [solution.\"msrv 1.80.0\".\"beta 0.3\"]\nversion = \"0.3.1\"\nsha256 = \"{}\"\ndeps = [\n \"alpha\",\n \"gamma\",\n]\n\n\
         [solution.\"msrv 1.80.0\".\"gamma 1\"]\nversion = \"1.0.0\"\nsha256 = \"{}\"\n\n\
         [bindings.\"msrv 1.80.0\"]\napp = [\n \"beta\",\n]\n",
        checksum('2'),
        checksum('8'),
        checksum('5'),
        checksum('6'),
    );
    assert_eq!(scratch.read("project/subrosa.lock"), msrv);

    // The records go to a directory that cannot exist: the lock is the same, and the next resolve writes each record.
    let records = scratch.0.join("store/index-v2");
    fs::remove_dir_all(&records).unwrap();
    fs::write(&records, "").unwrap();
    let fresh = |what: &str| {
        fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
        scratch.forget();
        let output = scratch.sr(&url, &["lock"]);
        assert_eq!(output.status.code(), Some(0), "{what}: {}", text(&output.stderr));
        assert_eq!(scratch.read("project/subrosa.lock"), msrv, "{what}");
    };
    fresh("unwritten");
    fs::remove_file(&records).unwrap();
    fresh("written");
    assert_eq!(fs::read_dir(&records).unwrap().count(), 3);
}

/// Contract: an index at a URL has at most `max(128, jobs)` reads in flight. A registry with no credential
/// provider reads its index files beside its `config.json`. A guess that is in flight when the resolve ends is waste,
/// and a guess that no read started is none. The lock prefers 130 packages that the manifest no longer names, and the
/// origin answers no request. The guesses of a lock start before the solve starts, and the solve (1 decision) can end at
/// once. So the resolve starts 128 guesses, and each one is in flight at its end. Catches a bound of 129 reads, index
/// reads that wait for `config.json`, a guess in flight that is no waste, a guess with no read that is waste, and
/// guesses of a lock that start only beside the solve, so a solve that ends first starts none. Oracle: the bound of
/// the metadata bridge, and the 130 records of the lock.
#[test]
fn a_resolve_starts_at_most_128_reads_of_an_index_at_a_url() {
    let scratch = Scratch::new("in-flight", "");
    let names: Vec<String> = (0..130).map(|at| format!("p{at:03}")).collect();
    let mut deps = String::new();
    for name in &names {
        scratch.write(
            &format!("registry/{}/{}/{name}", name.get(..2).unwrap(), name.get(2..).unwrap()),
            &format!(
                r#"{{"name":"{name}","vers":"1.0.0","deps":[],"cksum":"{}","features":{{}},"yanked":false,"pubtime":"2020-01-01T00:00:00Z"}}"#,
                "0".repeat(64),
            ),
        );
        writeln!(deps, "{name} = \"1\"").unwrap();
    }
    scratch.write(
        "project/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\n{deps}"),
    );
    let first = scratch.sr("registry", &["lock"]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    scratch.write("project/subrosa.toml", "[package]\nname = \"app\"\n");
    // An origin that takes each connection and answers no request. The connections close when `sr` ends.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    std::thread::spawn(move || listener.incoming().flatten().collect::<Vec<_>>());
    let json = scratch.sr(&url, &["lock", "--format", "json", "--set", "jobs=2"]);
    let stdout = text(&json.stdout);
    assert_eq!(json.status.code(), Some(0), "{}{stdout}", text(&json.stderr));
    let record = stdout.lines().find(|line| line.starts_with(r#"{"type":"resolve","#));
    assert!(
        record.is_some_and(
            |record| record.ends_with(r#""requests":0,"decisions":1,"backtracks":0,"guesses":128,"wasted":128}"#)
        ),
        "{stdout}"
    );
}

/// Contract: cache writes take batches of at most 64 reads, and at most 256 reads
/// wait for a write. The reads that wait for `config.json` settle together when it comes, so more than one batch of
/// records waits at once. The writer still starts, and the resolve reads each of its 400 index files. The origin
/// answers `config.json` after 100 index files, and each index file 10 ms late, so the other reads go on after it.
/// Catches a writer that waits while more than one batch waits: the reads stop at 256 records, and the resolve never
/// ends. Oracle: the bounds of the metadata bridge, and the 400 records of the lock, by hand. A deadline of 30 s guards
/// the hold of `config.json`.
#[test]
fn records_that_wait_for_config_json_write_in_batches() {
    use std::{sync::Arc, time::Duration};
    let scratch = Scratch::new("batches", "");
    let checksum = "0".repeat(64);
    let (mut deps, mut expected) = (String::new(), String::new());
    for at in 0..400 {
        let name = format!("p{at:03}");
        scratch.write(
            &format!("registry/{}/{}/{name}", name.get(..2).unwrap(), name.get(2..).unwrap()),
            &format!(
                r#"{{"name":"{name}","vers":"1.0.0","deps":[],"cksum":"{checksum}","features":{{}},"yanked":false,"pubtime":"2020-01-01T00:00:00Z"}}"#,
            ),
        );
        writeln!(deps, "{name} = \"1\"").unwrap();
        writeln!(
            expected,
            "[package.\"{name} 1\"]\nversion = \"1.0.0\"\nsha256 = \"{checksum}\"\n"
        )
        .unwrap();
    }
    scratch.write(
        "project/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\n{deps}"),
    );
    let hold = Arc::new(Hold::default());
    hold.arm("/config.json", Duration::from_secs(30));
    let (held, dir) = (Arc::clone(&hold), scratch.0.join("registry"));
    let (url, log) = origin::origin(move |asked| {
        match asked.path.as_str() {
            "/config.json" => held.wait(asked),
            _ => std::thread::sleep(Duration::from_millis(10)),
        }
        match fs::read(dir.join(asked.path.trim_start_matches('/'))) {
            Ok(bytes) => (200, Vec::new(), bytes),
            Err(_) => (404, Vec::new(), Vec::new()),
        }
    });
    let (released, answered) = (Arc::clone(&hold), Arc::clone(&log));
    let watcher = std::thread::spawn(move || {
        for _ in 0..30_000 {
            if answered.lock().unwrap().len() >= 100 {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        released.release();
    });
    let locked = scratch.sr(&url, &["lock"]);
    watcher.join().unwrap();
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    assert!(!hold.state.lock().unwrap().late, "`config.json` came at its deadline");
    let lock = scratch.read("project/subrosa.lock");
    assert_eq!(
        lock.get(lock.find("[package.").unwrap()..).unwrap(),
        expected.trim_end().to_owned() + "\n"
    );
}

/// Contract: a read that ended while the `config.json` of its index is read waits for that file, and
/// holds back no read of another key. It is a guess that started, so a guess that no solve reads is waste. Here the
/// origin of crates.io answers no `config.json`, and the lock prefers `p000` of crates.io, which the manifest no
/// longer names. The read of `p000` ends first. Then `corp` answers `kilo`, whose newest version guesses `dee1`.
/// `mike` takes `kilo 1.0.0`, which needs `dee2`, which no guess named. No solve reads `p000` or `dee1`, the two
/// wasted guesses. Catches a wait for `config.json` that holds back the read of another key, and a waiting read that
/// is no waste. Oracle: the records of `corp`, by hand, and the log of crates.io: its origin answers `p000` 300 ms
/// before `corp` answers `kilo`. A deadline of 30 s guards each hold.
#[test]
fn a_read_that_waits_for_its_config_holds_back_no_other_read() {
    use std::{sync::Arc, time::Duration};
    let scratch = Scratch::new("waiting", "p000 = \"1\"\n");
    let line = |name: &str, version: &str, deps: &[(&str, &str)]| {
        let deps: Vec<String> = (deps.iter())
            .map(|(dep, req)| {
                format!(
                    r#"{{"name":"{dep}","req":"{req}","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}}"#
                )
            })
            .collect();
        format!(
            r#"{{"name":"{name}","vers":"{version}","deps":[{}],"cksum":"{}","features":{{}},"yanked":false,"pubtime":"2020-01-01T00:00:00Z"}}{}"#,
            deps.join(","),
            "0".repeat(64),
            "\n"
        )
    };
    scratch.write("registry/p0/00/p000", &line("p000", "1.0.0", &[]));
    let first = scratch.sr("registry", &["lock"]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    scratch.write("corp/config.json", &scratch.read("registry/config.json"));
    let kilo = line("kilo", "1.0.0", &[("dee2", "^1")]) + &line("kilo", "1.1.0", &[("dee1", "^1")]);
    scratch.write("corp/ki/lo/kilo", &kilo);
    scratch.write("corp/mi/ke/mike", &line("mike", "1.0.0", &[("kilo", "=1.0.0")]));
    scratch.write("corp/de/e1/dee1", &line("dee1", "1.0.0", &[]));
    scratch.write("corp/de/e2/dee2", &line("dee2", "1.0.0", &[]));
    let (config, answer) = (Arc::new(Hold::default()), Arc::new(Hold::default()));
    config.arm("/config.json", Duration::from_secs(30));
    answer.arm("/ki/lo/kilo", Duration::from_secs(30));
    let (index, log) = held(scratch.0.join("registry"), Arc::clone(&config));
    let (corp, _) = held(scratch.0.join("corp"), Arc::clone(&answer));
    let (released, read) = (Arc::clone(&answer), Arc::clone(&log));
    let watcher = std::thread::spawn(move || {
        for _ in 0..3000 {
            if read.lock().unwrap().iter().any(|line| line.starts_with("/p0/00/p000")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(300));
        released.release();
    });
    scratch.write(
        "project/subrosa.toml",
        &format!(
            "[package]\nname = \"app\"\n\n[deps]\nkilo = {{ registry = \"corp\", version = \"1\" }}\n\
             mike = {{ registry = \"corp\", version = \"1\" }}\n\n[registries]\ncorp = {{ index = \"sparse+{corp}/\" }}\n"
        ),
    );
    let json = scratch.sr(&index, &["lock", "--format", "json"]);
    watcher.join().unwrap();
    let stdout = text(&json.stdout);
    assert_eq!(json.status.code(), Some(0), "{}{stdout}", text(&json.stderr));
    assert!(
        !answer.state.lock().unwrap().late,
        "`corp` answered `kilo` at its deadline"
    );
    assert!(
        config.saw(|held| held.closed),
        "the request of `config.json` stays open"
    );
    let record = stdout.lines().find(|line| line.starts_with(r#"{"type":"resolve","#));
    assert!(
        record.is_some_and(|record| record.ends_with(r#""wasted":2}"#)),
        "{stdout}"
    );
    let lock = scratch.read("project/subrosa.lock");
    let start = lock.find("[package.").unwrap();
    let sha256 = "0".repeat(64);
    assert_eq!(
        lock.get(start..).unwrap(),
        format!(
            "[package.\"dee2 1 (registry corp)\"]\nversion = \"1.0.0\"\nsha256 = \"{sha256}\"\n\n\
             [package.\"kilo 1 (registry corp)\"]\nversion = \"1.0.0\"\nsha256 = \"{sha256}\"\ndeps = [\n \"dee2\",\n]\n\n\
             [package.\"mike 1 (registry corp)\"]\nversion = \"1.0.0\"\nsha256 = \"{sha256}\"\ndeps = [\n \"kilo\",\n]\n"
        )
    );
}

/// Contract: the root `[registries]` names each alternative registry and the URL of its sparse index. Registry
/// requirements resolve from that index. Lock records name the registry. Index edges without registry names stay
/// there. `[options]` records URLs, so URL changes trigger resolution. An edge that names a third registry by the URL
/// of its index takes the registry of `[registries]` at that URL. Unknown `[registries]` names or URLs cause SR6006.
/// With no machine key `index`, a crates.io requirement is SR6006 with help that names that key. Git indexes cause
/// SR1003, reserved `crates-io` names SR1005, and missing registry `index` SR1004, each the one error of its table.
/// Catches registry reads or edges redirected to crates.io, unread third registries, replay after registry moves, and
/// git indexes treated as empty packages. Catches help that sends crates.io to `[registries]`, and a git index also
/// named as a missing index. Oracle: fixture, Cargo book index-dependency `registry` format (`sparse+` plus URL), and
/// hand-read lock grammar.
#[test]
fn an_alternative_registry_resolves_from_its_own_index() {
    let scratch = Scratch::new("registries", "");
    let (url, log) = sparse(scratch.0.join("registry"));
    let manifest = |deps: &str, registries: &str| {
        scratch.write(
            "project/subrosa.toml",
            &format!("[package]\nname = \"app\"\n\n[deps]\n{deps}\n[registries]\n{registries}"),
        );
    };
    let beta = "beta = { registry = \"corp\", version = \"0.3\" }\n";
    manifest(beta, &format!("corp = {{ index = \"sparse+{url}/\" }}\n"));
    let first = scratch.sr("", &["lock", "--set", "index="]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    assert_eq!(
        text(&first.stdout),
        "subrosa.lock: added alpha 1 (registry corp) 1.1.0\nsubrosa.lock: added beta 0.3 (registry corp) 0.3.1\n"
    );
    let expected = format!(
        "version = \"1.0\"\n\n[options]\nduplicates = \"deny-public\"\nmin-publish-age = \"1 week\"\n\
         registries.corp = \"{url}\"\n\n[member.app]\ndir = \"\"\nrequires.deps = [\n \
         {{ key = \"deps.beta\", version = \"^0.3\", registry = \"corp\" }},\n]\n\n\
         [package.\"alpha 1 (registry corp)\"]\nversion = \"1.1.0\"\nsha256 = \"{}\"\n\n\
         [package.\"beta 0.3 (registry corp)\"]\nversion = \"0.3.1\"\nsha256 = \"{}\"\ndeps = [\n \"alpha\",\n]\n",
        checksum('2'),
        checksum('5'),
    );
    assert_eq!(scratch.read("project/subrosa.lock"), expected);
    assert_eq!(
        origin::taken(&log),
        ["/al/ph/alpha 200", "/be/ta/beta 200", "/config.json 200"]
    );
    // A transitive package of the same name in a different registry cannot use this patch.
    manifest(
        beta,
        &format!("corp = {{ index = \"sparse+{url}/\" }}\n[patch]\nalpha = {{ from = 'crates-io', path = 'local' }}\n"),
    );
    let refused = scratch.sr("", &["lock", "--set", "index="]);
    let error = text(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{error}");
    assert!(
        error.contains("SR6013") && error.contains("different registry `corp`"),
        "{error}"
    );
    assert_eq!(scratch.read("project/subrosa.lock"), expected);
    // An index line identifies a third registry by index URL, as Cargo does. Resolution selects `[registries]` entry
    // `side` at that URL. A URL that `[registries]` does not hold is SR6006.
    let line = |name: &str, deps: &str, digit: char| {
        format!(
            r#"{{"name":"{name}","vers":"1.0.0","deps":[{deps}],"cksum":"{}","features":{{}},"yanked":false,"pubtime":"2026-01-01T00:00:00Z"}}{}"#,
            checksum(digit),
            "\n"
        )
    };
    let edge = format!(
        r#"{{"name":"omega","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal","registry":"sparse+{url}/side/"}}"#
    );
    scratch.write("registry/de/lt/delta", &line("delta", &edge, '8'));
    scratch.write("registry/side/config.json", &scratch.read("registry/config.json"));
    scratch.write("registry/side/om/eg/omega", &line("omega", "", '9'));
    // A registry replacement must also satisfy the patch version. The later corp release must not win.
    scratch.write("registry/side/al/ph/alpha", &line("alpha", "", '1'));
    manifest(
        "alpha = { registry = 'side', version = '1' }\n",
        &format!(
            "corp = {{ index = 'sparse+{url}/' }}\nside = {{ index = '{url}/side' }}\n\
         [patch]\nalpha = {{ from = 'side', registry = 'corp', version = '=1.0.0' }}\n"
        ),
    );
    let limited = scratch.sr("", &["lock", "--set", "index="]);
    assert_eq!(limited.status.code(), Some(0), "{}", text(&limited.stderr));
    let patched = scratch.read("project/subrosa.lock");
    assert!(
        patched.contains("[package.\"alpha 1 (registry corp)\"]\nversion = \"1.0.0\""),
        "{patched}"
    );
    scratch.write("project/subrosa.lock", &expected);
    let deps = format!("{beta}delta = {{ registry = \"corp\", version = \"1\" }}\n");
    let corp = format!("corp = {{ index = \"sparse+{url}/\" }}\n");
    manifest(&deps, &format!("{corp}side = {{ index = \"{url}/side\" }}\n"));
    let third = scratch.sr("", &["lock", "--set", "index="]);
    assert_eq!(
        text(&third.stdout),
        "subrosa.lock: added delta 1 (registry corp) 1.0.0\nsubrosa.lock: added omega 1 (registry side) 1.0.0\n",
        "{}",
        text(&third.stderr)
    );
    manifest(&deps, &corp);
    let unnamed = text(&scratch.sr("", &["lock", "--set", "index="]).stderr);
    let unavailable =
        format!("error[SR6006]: the metadata of the registry `{url}/side` is not available on this machine");
    assert!(unnamed.starts_with(&unavailable), "{unnamed}");
    // Another URL of `corp` is another input, so the lock resolves again from it: here an origin with no index.
    manifest(beta, &format!("corp = {{ index = \"{url}/moved\" }}\n"));
    let moved = text(&scratch.sr("", &["lock", "--set", "index="]).stderr);
    let refused = format!("error[SR6006]: the registry `corp` serves no sparse index at `{url}/moved`");
    assert!(moved.starts_with(&refused), "{moved}");
    let code = |deps: &str, registries: &str| {
        manifest(deps, registries);
        let stderr = text(&scratch.sr("", &["lock", "--set", "index="]).stderr);
        stderr.lines().next().unwrap_or_default().to_owned()
    };
    assert_eq!(
        code(
            &beta.replace("corp", "other"),
            &format!("corp = {{ index = \"{url}\" }}\n")
        ),
        "error[SR6006]: the metadata of the registry `other` is not available on this machine"
    );
    // With no `index`, subrosa knows no index of crates.io, and the help names that key, not `[registries]`.
    manifest("beta = \"0.3\"\n", "");
    let unset = text(&scratch.sr("", &["lock", "--set", "index="]).stderr);
    let help = "error[SR6006]: the metadata of the registry `crates-io` is not available on this machine\n  = help: set \
                the `index` key to the URL of a sparse index, or to a directory in its layout\n";
    assert!(unset.starts_with(help), "{unset}");
    // Each refused table gives one error.
    for (registries, refused) in [
        ("corp = { index = \"git://example.org/index\" }\n", "error[SR1003]"),
        ("crates-io = { index = \"https://index.crates.io\" }\n", "error[SR1005]"),
        ("corp = {}\n", "error[SR1004]"),
    ] {
        manifest("", registries);
        let stderr = text(&scratch.sr("", &["lock", "--set", "index="]).stderr);
        let errors: Vec<&str> = (stderr.lines())
            .filter_map(|line| line.get(..13).filter(|code| code.starts_with("error[")))
            .collect();
        assert_eq!(errors, [refused], "{registries}: {stderr}");
    }
}

/// PowerShell 7 credential fixture. Writes generic `-Target` credentials with UTF-8 `-Secret` through `CredWriteW`,
/// as Cargo does. Omitting `-Secret` deletes them.
#[cfg(windows)]
const WINCRED: &str = r#"param([string]$Target, [string]$Secret)
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class Wincred {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct Credential {
        public uint Flags;
        public uint Type;
        public string TargetName;
        public string Comment;
        public uint LastWrittenLow;
        public uint LastWrittenHigh;
        public uint CredentialBlobSize;
        public IntPtr CredentialBlob;
        public uint Persist;
        public uint AttributeCount;
        public IntPtr Attributes;
        public string TargetAlias;
        public string UserName;
    }
    [DllImport("advapi32.dll", EntryPoint = "CredWriteW", CharSet = CharSet.Unicode, SetLastError = true)]
    public static extern bool Write(ref Credential credential, uint flags);
    [DllImport("advapi32.dll", EntryPoint = "CredDeleteW", CharSet = CharSet.Unicode, SetLastError = true)]
    public static extern bool Delete(string target, uint type, uint flags);
}
'@
if ($Secret) {
    $bytes = [Text.Encoding]::UTF8.GetBytes($Secret)
    $blob = [Runtime.InteropServices.Marshal]::AllocHGlobal($bytes.Length)
    [Runtime.InteropServices.Marshal]::Copy($bytes, 0, $blob, $bytes.Length)
    $credential = New-Object Wincred+Credential
    $credential.Type = 1
    $credential.TargetName = $Target
    $credential.CredentialBlobSize = $bytes.Length
    $credential.CredentialBlob = $blob
    $credential.Persist = 2
    if (-not [Wincred]::Write([ref]$credential, 0)) {
        throw "CredWriteW failed: $([Runtime.InteropServices.Marshal]::GetLastWin32Error())"
    }
} elseif (-not [Wincred]::Delete($Target, 1, 0)) {
    throw "CredDeleteW failed: $([Runtime.InteropServices.Marshal]::GetLastWin32Error())"
}
"#;

/// A generic credential of the Credential Manager, which its drop deletes: the script [`WINCRED`] and the target.
#[cfg(windows)]
struct Credential(PathBuf, String);

#[cfg(windows)]
impl Credential {
    fn write(scratch: &Scratch, target: &str, secret: &str) -> Self {
        scratch.write("wincred.ps1", WINCRED);
        let credential = Self(scratch.0.join("wincred.ps1"), target.to_owned());
        let written = credential.run(&["-Secret", secret]);
        assert!(written.status.success(), "{}", text(&written.stderr));
        credential
    }

    fn run(&self, extra: &[&str]) -> Output {
        let script = self.0.display().to_string();
        let args = [&["-NoProfile", "-File", &script, "-Target", &self.1][..], extra].concat();
        Command::new("pwsh").args(args).output().unwrap()
    }
}

#[cfg(windows)]
impl Drop for Credential {
    fn drop(&mut self) {
        drop(self.run(&[]));
    }
}

/// A project that depends on `beta` of the registry `corp`, and a local origin of the fixture registry. Under
/// `/private` the origin answers 401 with no token `s3cret`, and its `config.json` sets `auth-required`. Under
/// `/mirror` it asks for no token.
fn private_registry(name: &str) -> (Scratch, String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let scratch = Scratch::new(name, "beta = { registry = \"corp\", version = \"0.3\" }\n");
    let registry = scratch.0.join("registry");
    let (url, log) = origin::origin(move |asked| {
        let (private, path) = match asked.path.strip_prefix("/private") {
            Some(path) => (true, path),
            None => (false, asked.path.trim_start_matches("/mirror")),
        };
        if private && asked.authorization.as_deref() != Some("s3cret") {
            return (401, Vec::new(), Vec::new());
        }
        match fs::read(registry.join(path.trim_start_matches('/'))) {
            Ok(bytes) if path == "/config.json" && private => {
                let config = String::from_utf8(bytes)
                    .unwrap()
                    .replace('}', ",\"auth-required\":true}");
                (200, Vec::new(), config.into_bytes())
            }
            Ok(bytes) => (200, Vec::new(), bytes),
            Err(_) => (404, Vec::new(), Vec::new()),
        }
    });
    let manifest = scratch.read("project/subrosa.toml");
    scratch.write(
        "project/subrosa.toml",
        &format!("{manifest}\n[registries]\ncorp = {{ index = \"{url}/private\" }}\n"),
    );
    (scratch, url, log)
}

/// `sr lock` of the project of [`private_registry`] with no lock, an empty store, no index of `crates-io`, and each
/// `registries.corp.<value>` of `set`.
fn lock_corp(scratch: &Scratch, set: &[&str]) -> Output {
    fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap_or_default();
    fs::remove_dir_all(scratch.0.join("store")).unwrap_or_default();
    let sets: Vec<String> = set.iter().map(|value| format!("registries.corp.{value}")).collect();
    let mut args = vec!["lock", "--set", "index="];
    for value in &sets {
        args.extend(["--set", value]);
    }
    scratch.sr("", &args)
}

/// Contract: credential requests use the provider named by machine key `registries.<name>.credential-provider`.
/// Cargo protocol version 1 runs the program with `--cargo-plugin`, writes one request, and reads hello and response.
/// The program is a shell script on Unix, and a script of PowerShell 7 on Windows, whose lines end in CR LF. Its
/// `config.json` answers 401 with no token, and each read of its index waits for the token, so no index request goes
/// out without it. Also `cargo:token-from-stdout`. With no provider, with `cargo:token` and no token variable, and
/// with the keychain of another host, the resolve is SR7005. So it is with a provider that offers no
/// version 1, a token of more than 64 KiB, and a built-in provider of Cargo that subrosa does not run, each with its reason.
/// The machine key `registries.<name>.mirror` names an index that subrosa reads in place of the registry, and the lock
/// keeps the URL of the registry. Catches missing credentials, premature token disclosure, providers without
/// `--cargo-plugin`, file-based tokens, built-in keychains treated as programs, and mirrors changing locks. Catches
/// unbounded provider output, a hello of another version taken for no hello, and built-in providers run as programs.
/// Oracle: the protocol of Cargo (RFC 3139 and `cargo-credential`), the log of the origin, and the fixture, read by
/// hand.
#[test]
fn a_credential_comes_from_its_provider_and_a_mirror_keeps_the_lock() {
    let (scratch, url, log) = private_registry("credential");
    // Providers use host programs: Unix shell scripts or Windows PowerShell 7 scripts run by `pwsh -NoProfile -File`.
    // Its lines end in CR LF there.
    #[cfg(unix)]
    let (provider, stdout, newer, large) = {
        scratch.write(
            "provider",
            "#!/bin/sh\n[ \"$1\" = --cargo-plugin ] || exit 3\nprintf '{\"v\":[1]}\\n'\nread request\ncase \"$request\" in\n\
             *'\"name\":\"corp\"'*'\"kind\":\"get\",\"operation\":\"read\"'*) \
             printf '{\"Ok\":{\"kind\":\"get\",\"token\":\"s3cret\",\"cache\":\"session\"}}\\n' ;;\n\
             *) printf '{\"Err\":{\"kind\":\"not-found\"}}\\n' ;;\nesac\n",
        );
        scratch.write("stdout", "#!/bin/sh\necho \" s3cret \"\n");
        scratch.write("newer", "#!/bin/sh\nprintf '{\"v\":[2]}\\n'\nread request\n");
        scratch.write("large", "#!/bin/sh\nhead -c 65537 /dev/zero | tr '\\0' x\n");
        for script in ["provider", "stdout", "newer", "large"] {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(scratch.0.join(script), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = |script: &str| scratch.0.join(script).display().to_string();
        (path("provider"), path("stdout"), path("newer"), path("large"))
    };
    #[cfg(windows)]
    let (provider, stdout, newer, large) = {
        scratch.write(
            "provider.ps1",
            concat!(
                "if ($args[0] -ne '--cargo-plugin') { exit 3 }\n",
                r#"[Console]::Out.WriteLine('{"v":[1]}')"#,
                "\n$request = [Console]::In.ReadLine()\n",
                r#"if ($request -like '*"name":"corp"*"kind":"get","operation":"read"*') {"#,
                "\n",
                r#"    [Console]::Out.WriteLine('{"Ok":{"kind":"get","token":"s3cret","cache":"session"}}')"#,
                "\n} else {\n",
                r#"    [Console]::Out.WriteLine('{"Err":{"kind":"not-found"}}')"#,
                "\n}\n",
            ),
        );
        scratch.write("stdout.ps1", "Write-Output ' s3cret '\n");
        scratch.write(
            "newer.ps1",
            "[Console]::Out.WriteLine('{\"v\":[2]}')\n$request = [Console]::In.ReadLine()\n",
        );
        scratch.write("large.ps1", "[Console]::Out.Write('x' * 65537)\n");
        let pwsh = |script: &str| format!("pwsh -NoProfile -File {}", scratch.0.join(script).display());
        (
            pwsh("provider.ps1"),
            pwsh("stdout.ps1"),
            pwsh("newer.ps1"),
            pwsh("large.ps1"),
        )
    };
    let lock = |set: &[&str]| lock_corp(&scratch, set);
    let given = format!("credential-provider={provider}");
    let first = lock(&[&given]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    assert_eq!(
        origin::taken(&log),
        [
            "/private/al/ph/alpha 200",
            "/private/be/ta/beta 200",
            "/private/config.json 200",
            "/private/config.json 401"
        ]
    );
    let locked = scratch.read("project/subrosa.lock");
    assert!(
        locked.contains(&format!("registries.corp = \"{url}/private\"\n")),
        "{locked}"
    );
    let stdout = format!("credential-provider=cargo:token-from-stdout {stdout}");
    let piped = lock(&[&stdout]);
    assert_eq!(piped.status.code(), Some(0), "{}", text(&piped.stderr));
    assert_eq!(origin::taken(&log).len(), 4);
    let first_line = |output: Output| {
        let stderr = text(&output.stderr);
        stderr
            .lines()
            .find(|line| line.starts_with("error["))
            .unwrap_or_default()
            .to_owned()
    };
    let refused = "error[SR7005]: the registry `corp` asks for a credential, and";
    assert!(first_line(lock(&[])).starts_with(&format!("{refused} the machine names no credential provider")));
    assert_eq!(
        first_line(lock(&["credential-provider=cargo:token"])),
        format!(
            "{refused} its provider gave none: `cargo:token` reads only `CARGO_REGISTRIES_CORP_TOKEN`, which is not set"
        )
    );
    // The keychain of another host gives no token. No keychain of this host is read.
    let other = if cfg!(windows) {
        "cargo:macos-keychain"
    } else {
        "cargo:wincred"
    };
    assert_eq!(
        first_line(lock(&[&format!("credential-provider={other}")])),
        format!("{refused} its provider gave none: `{other}` reads a keychain that this host does not have")
    );
    // A provider of another version, a token of more than 64 KiB, and a built-in provider of Cargo that subrosa does not
    // run give no token.
    for (provider, why) in [
        (newer, "it offers no version 1 of the protocol".to_owned()),
        (
            format!("cargo:token-from-stdout {large}"),
            "it wrote more than 65536 bytes".to_owned(),
        ),
        (
            "cargo:1password".to_owned(),
            "subrosa runs no built-in provider `cargo:1password` of Cargo: name the program of a provider".to_owned(),
        ),
    ] {
        assert_eq!(
            first_line(lock(&[&format!("credential-provider={provider}")])),
            format!("{refused} its provider gave none: {why}")
        );
    }
    // A mirror serves the index with no credential, and the lock keeps the URL of the registry.
    origin::taken(&log);
    let mirror = format!("mirror={url}/mirror");
    let mirrored = lock(&[&mirror]);
    assert_eq!(mirrored.status.code(), Some(0), "{}", text(&mirrored.stderr));
    assert_eq!(scratch.read("project/subrosa.lock"), locked);
    assert_eq!(
        origin::taken(&log),
        [
            "/mirror/al/ph/alpha 200",
            "/mirror/be/ta/beta 200",
            "/mirror/config.json 200"
        ]
    );
}

/// Contract: `cargo:wincred` reads the generic credential that Cargo writes in the Credential Manager,
/// `cargo-registry:<index URL>`, with the token in UTF-8. With no credential, the resolve is SR7005. A key-based ssh
/// logon, as on the Windows lane, has no credential vault (error 1312). Catches a read of a name other than the one
/// that Cargo writes, and a missing credential that is not SR7005. Oracle: the name and the blob that `cargo:wincred`
/// of Cargo writes.
#[cfg(windows)]
#[test]
#[ignore = "CredWriteW needs a logon session with a credential vault, so the remote batch runs it in a password logon"]
fn cargo_wincred_reads_the_credential_that_cargo_writes() {
    let (scratch, url, log) = private_registry("wincred");
    // The port makes the name of the credential unique, and its drop deletes it.
    let credential = Credential::write(&scratch, &format!("cargo-registry:sparse+{url}/private/"), "s3cret");
    let wincred = "credential-provider=cargo:wincred";
    let read = lock_corp(&scratch, &[wincred]);
    assert_eq!(read.status.code(), Some(0), "{}", text(&read.stderr));
    assert_eq!(origin::taken(&log).len(), 4);
    drop(credential);
    let none = text(&lock_corp(&scratch, &[wincred]).stderr);
    let expected = concat!(
        "error[SR7005]: the registry `corp` asks for a credential, and its provider gave none: ",
        "it holds no token for the registry"
    );
    assert_eq!(none.lines().next().unwrap_or_default(), expected);
}

/// Contract: the key `tls-roots` names the roots of the client of the network. Unreadable bundles fail the
/// first HTTPS request with SR7001 naming the bundle. Never falls back to host trust stores. `net-driver` takes
/// `epoll` on Linux alone, and each other value is SR1016. A request goes to the proxy that `https_proxy` names, and
/// its failure names the proxy. A proxy variable that names no proxy URL is SR1016, which names the variable alone,
/// because a proxy URL can hold a password. Catches client settings or variables not propagated, root failures under
/// incorrect codes, unavailable drivers selected, and passwords in errors. Oracle: the surface table and its codes,
/// read by hand.
#[test]
fn the_keys_of_the_network_reach_the_client() {
    let scratch = Scratch::new("keys", "beta = \"0.3\"\n");
    // The listener takes each connect and sends nothing: the client fails before its ClientHello.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let bundle = scratch.0.join("none.pem");
    let roots = format!("tls-roots={}", bundle.display());
    let refused = text(&scratch.sr(&url, &["lock", "--set", &roots]).stderr);
    let first = format!(
        "error[SR7001]: cannot fetch `{url}/config.json`: cannot read the roots of `{}`:",
        bundle.display()
    );
    assert!(refused.starts_with(&first), "{refused}");
    // No lock exists until the drivers below: a lock that replays makes no request, so it reaches no proxy.
    let proxy = format!("http://{REFUSING}");
    let through = text(&scratch.sr_with(&url, &["lock"], &[("https_proxy", &proxy)]).stderr);
    let host = url.trim_start_matches("https://");
    let first =
        format!("error[SR7004]: cannot fetch `{url}/config.json`: cannot connect to {host}: the proxy {REFUSING}: ");
    assert!(through.starts_with(&first), "{through}");
    let secret = [("HTTPS_PROXY", "https://user:secret@127.0.0.1:1")];
    let bad = text(&scratch.sr_with(&url, &["lock"], &secret).stderr);
    assert!(
        bad.starts_with("error[SR1016]: `HTTPS_PROXY` names no proxy that subrosa takes\n") && !bad.contains("secret"),
        "{bad}"
    );
    for driver in ["kqueue", "epoll"] {
        let set = format!("net-driver={driver}");
        let output = scratch.sr("registry", &["lock", "--set", &set]);
        let taken = driver == "epoll" && cfg!(target_os = "linux");
        assert_eq!(
            output.status.code(),
            Some(if taken { 0 } else { 1 }),
            "{}",
            text(&output.stderr)
        );
        if !taken {
            let message = format!("error[SR1016]: `net-driver` takes `epoll`, and only on Linux, not `{driver}`\n");
            assert!(text(&output.stderr).starts_with(&message), "{}", text(&output.stderr));
        }
    }
}

/// Contract: unreadable metadata causes SR6006, never SR6010 conflict. Covers missing
/// `config.json`, non-crates-io registries, and unreadable index files. A package with no index file has no version,
/// as status 404 is in the sparse protocol, so its requirement is a conflict. A lock that exists and cannot be opened
/// is SR0012. Catches read failures or other registries treated as versionless packages and crates.io
/// indexes used for other registries. Catches missing files treated as failures and unreadable locks treated as
/// absent. Oracle: the fixture registry, read by hand.
#[test]
fn metadata_that_cannot_be_read_is_no_conflict() {
    let scratch = Scratch::new("metadata", "");
    let code = |index: &str, deps: &str| {
        scratch.write(
            "project/subrosa.toml",
            &format!("[package]\nname = \"app\"\n\n[deps]\n{deps}"),
        );
        let stderr = text(&scratch.sr(index, &["lock"]).stderr);
        stderr.get(..13).unwrap_or(&stderr).to_owned()
    };
    assert_eq!(code("none", "beta = \"0.3\"\n"), "error[SR6006]");
    assert_eq!(
        code("registry", "corp = { registry = \"corp\", version = \"1\" }\n"),
        "error[SR6006]"
    );
    assert_eq!(code("registry", "nope = \"1\"\n"), "error[SR6010]");
    // A link to itself cannot be opened, also by root, and the error is no missing file.
    #[cfg(unix)]
    {
        fs::remove_file(scratch.0.join("registry/al/ph/alpha")).unwrap();
        std::os::unix::fs::symlink("alpha", scratch.0.join("registry/al/ph/alpha")).unwrap();
        assert_eq!(code("registry", "beta = \"0.3\"\n"), "error[SR6006]");
        // A lock that exists and cannot be opened is SR0012, never a missing lock. No Unix host opens a socket.
        std::os::unix::net::UnixListener::bind(scratch.0.join("project/subrosa.lock")).unwrap();
        assert_eq!(code("registry", ""), "error[SR0012]");
    }
}

/// Contract: a lock with merge markers reads as its two sides, each a set of preferences. The
/// resolve takes the newer version of each bucket, writes one clean lock, and reports each move against our side.
/// Catches rejected merge markers, resolution using one side only, and ignored sides replaced by newest `alpha
/// 1.2.0`. Oracle: the lock rules and the fixture, read by hand.
#[test]
fn a_lock_with_merge_markers_resolves() {
    let scratch = Scratch::new("merge", "beta = \"0.3\"\n");
    let alpha = scratch.read("registry/al/ph/alpha") + ALPHA_1_2;
    scratch.write("registry/al/ph/alpha", &alpha);
    let clean = locked("", false);
    let theirs = format!("version = \"1.1.0\"\nsha256 = \"{}\"\n", checksum('2'));
    let ours = format!("version = \"1.0.0\"\nsha256 = \"{}\"\n", checksum('1'));
    let conflicted = clean.replace(
        &theirs,
        &format!("<<<<<<< ours\n{ours}=======\n{theirs}>>>>>>> theirs\n"),
    );
    scratch.write("project/subrosa.lock", &conflicted);
    let merged = scratch.sr("registry", &["lock"]);
    assert_eq!(merged.status.code(), Some(0), "{}", text(&merged.stderr));
    assert_eq!(text(&merged.stdout), "subrosa.lock: moved alpha 1 1.0.0 to 1.1.0\n");
    assert_eq!(scratch.read("project/subrosa.lock"), clean);
}

/// The lock of a project with no requirement and the build toolchain `record`, a `[toolchain.build]` table.
fn toolchain_locked(record: &str) -> String {
    format!(
        "version = \"1.0\"\n\n[options]\nduplicates = \"deny-public\"\nmin-publish-age = \"1 week\"\n\n\
         [toolchain.build]\n{record}\n[member.app]\ndir = \"\"\n"
    )
}

/// The lock of `app` with the toolchain record `record` of the `nightly` role, whose input is `channel`.
fn nightly_locked(channel: &str, record: &str) -> String {
    format!(
        "version = \"1.0\"\n\n[options]\nduplicates = \"deny-public\"\nmin-publish-age = \"1 week\"\n\n\
         [toolchain.nightly]\nchannel = \"{channel}\"\n{record}\n[member.app]\ndir = \"\"\n"
    )
}

/// Contract: `sr update` moves the `[toolchain.nightly]` record of the input `nightly`
/// to the newest nightly of the dist, and the move names the date of each side. A machine key that names a local
/// toolchain for the record keeps it, as for the build record. A dated input keeps its record. Catches an update that
/// moves the record off a local nightly, a move that names two equal releases, and an update that moves a dated
/// record. Oracle: the fixture manifests, with their SHA-256 from `shasum -a 256`.
#[test]
fn an_update_moves_the_nightly_record_of_its_input() {
    let scratch = Scratch::new("nightly", "");
    let next = format!(
        "dist={}",
        crate::support::scratch::root()
            .join("tests/fixtures/dist-next")
            .display()
    );
    let october = "release = \"1.101.0-nightly\"\ndate = \"2026-10-15\"\n\
                   commit = \"7df81381d027710708209f36b98d11b1c88f8d2e\"\n\
                   manifest = \"sha256:dca34741bcb5126567588eedd15432d8605928b0e6183447bac61a21be0a7b24\"\n";
    let november = "release = \"1.101.0-nightly\"\ndate = \"2026-11-02\"\n\
                    commit = \"3e1f5a7c9b2d4e6f8a0c1e3f5a7c9b2d4e6f8a0c\"\n\
                    manifest = \"sha256:237a38303a65e0b748d698e1b234b3fd452f198daed81d90d824e46ca685c7ae\"\n";
    let local = format!("toolchains.nightly-2026-10-15={}", pinned::sysroot());
    let update = |key: &str| scratch.sr("registry", &["update", "--set", &next, "--set", key]);
    let nightly = |output: &Output| {
        text(&output.stdout)
            .lines()
            .filter(|line| line.contains("nightly"))
            .count()
    };
    scratch.write("project/subrosa.lock", &nightly_locked("nightly", october));
    let kept = update(&local);
    assert_eq!(
        (kept.status.code(), nightly(&kept)),
        (Some(0), 0),
        "{}",
        text(&kept.stderr)
    );
    assert!(scratch.read("project/subrosa.lock").contains(october));
    let moved = update("toolchains.nightly-2026-10-15=");
    assert!(
        text(&moved.stdout).contains(
            "subrosa.lock: moved toolchain nightly 1.101.0-nightly+2026-10-15 to 1.101.0-nightly+2026-11-02\n"
        ),
        "{}{}",
        text(&moved.stdout),
        text(&moved.stderr)
    );
    assert!(scratch.read("project/subrosa.lock").contains(november));
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[toolchain]\nnightly = \"nightly-2026-10-15\"\n",
    );
    scratch.write("project/subrosa.lock", &nightly_locked("nightly-2026-10-15", october));
    let dated = update("toolchains.nightly-2026-10-15=");
    assert_eq!(
        (dated.status.code(), nightly(&dated)),
        (Some(0), 0),
        "{}",
        text(&dated.stderr)
    );
    assert!(scratch.read("project/subrosa.lock").contains(october));
}

/// Contract: `sr lock` with `dist` records the selected `[toolchain] channel`, defaulting
/// to `stable`. Reads its rustup-style manifest path and verifies adjacent `.sha256`. Records rustc release, commit,
/// manifest date, and manifest SHA-256. It reports the record as a move. A replay reads no dist, and keeps the
/// release of `stable`, which `sr update` moves. A new channel with no dist is SR6006, and under `--locked` it is
/// SR6008. With no channel, a `rust-version` above the stable release is SR2001, and one equal to it holds. Catches
/// cargo commits replacing rustc commits, incorrect digests or dated-channel paths, missing release channels, and
/// accepted invalid commits. Catches dist reads during replay, toolchains retained on update, and old records
/// retained after channel changes. Catches stable releases below `rust-version` and rejected equal versions. Catches
/// missing checksum files or manifests reported as unreadable, and the reverse. Oracle: the fixture manifests, with
/// their SHA-256 from `shasum -a 256`.
#[test]
fn a_lock_records_the_build_toolchain_from_the_dist() {
    let scratch = Scratch::new("toolchain", "");
    let dist = format!(
        "dist={}",
        crate::support::scratch::root().join("tests/fixtures/dist").display()
    );
    let stable = toolchain_locked(
        "channel = \"stable\"\nrelease = \"1.99.1\"\ndate = \"2026-10-15\"\n\
         commit = \"58cf8f9c35b355199727627d07ae34a4e2846d67\"\n\
         manifest = \"sha256:325cf7c2e41279b82810dd5b019497cebb8e8a750cc7bd7071e4c73b135d3210\"\n",
    );
    let first = scratch.sr("registry", &["lock", "--set", &dist]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    assert_eq!(text(&first.stdout), "subrosa.lock: added toolchain build 1.99.1\n");
    assert_eq!(scratch.read("project/subrosa.lock"), stable);
    scratch.forget();
    let replay = scratch.sr("registry", &["lock", "--set", "dist=none"]);
    assert_eq!(
        (replay.status.code(), text(&replay.stdout)),
        (Some(0), String::new()),
        "{}",
        text(&replay.stderr)
    );
    // A newer stable release: `sr lock` keeps the locked one, and `sr update` moves to it.
    let next = format!(
        "dist={}",
        crate::support::scratch::root()
            .join("tests/fixtures/dist-next")
            .display()
    );
    let kept = scratch.sr("registry", &["lock", "--set", &next]);
    assert_eq!((kept.status.code(), text(&kept.stdout)), (Some(0), String::new()));
    let updated = scratch.sr("registry", &["update", "--set", &next]);
    assert_eq!(
        text(&updated.stdout),
        "subrosa.lock: moved toolchain build 1.99.1 to 1.100.0\n",
        "{}",
        text(&updated.stderr)
    );
    let stable = toolchain_locked(
        "channel = \"stable\"\nrelease = \"1.100.0\"\ndate = \"2026-11-12\"\n\
         commit = \"2b9e4c7d1a0f5e3b8c6d4a2f0e9b7c5d3a1f8e6b\"\n\
         manifest = \"sha256:833086738a70a831538e307f2d304d6f4883cea9f7c2a5cec76fedb97b515aff\"\n",
    );
    assert_eq!(scratch.read("project/subrosa.lock"), stable);
    // A release names `channel-rust-<release>.toml`. A commit that is not 40 hex digits is no channel manifest.
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[toolchain]\nchannel = \"1.99.1\"\n",
    );
    let short = include_str!("fixtures/dist/channel-rust-stable.toml")
        .replace("58cf8f9c35b355199727627d07ae34a4e2846d67", "58cf8f9c3");
    scratch.write("dist/channel-rust-1.99.1.toml", &short);
    scratch.write(
        "dist/channel-rust-1.99.1.toml.sha256",
        "136cd5e16549d4ab75cfbfb358cca17e8565d97ec81b38ed9635f96b3785637a  channel-rust-1.99.1.toml\n",
    );
    let release = scratch.sr(
        "registry",
        &["lock", "--set", &format!("dist={}", scratch.0.join("dist").display())],
    );
    let stderr = text(&release.stderr);
    assert_eq!(
        (
            release.status.code(),
            stderr.contains("channel-rust-1.99.1.toml` is not a channel manifest")
        ),
        (Some(1), true),
        "{stderr}"
    );

    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[toolchain]\nchannel = \"nightly-2026-10-15\"\n",
    );
    let no_local = format!("toolchains.{}=", pinned::channel());
    let unavailable = scratch.sr("registry", &["lock", "--set", &no_local]);
    let stderr = text(&unavailable.stderr);
    let message = "error[SR6006]: the toolchain `nightly-2026-10-15` needs its channel manifest, and no `dist` key \
                   names a dist\n";
    assert_eq!(
        (unavailable.status.code(), stderr.starts_with(message)),
        (Some(1), true),
        "{stderr}"
    );
    let refused = scratch.sr("registry", &["lock", "--locked", "--set", &dist, "--set", &no_local]);
    let stderr = text(&refused.stderr);
    assert_eq!(
        (refused.status.code(), stderr.contains("error[SR6008]")),
        (Some(1), true),
        "{stderr}"
    );
    assert_eq!(scratch.read("project/subrosa.lock"), stable);
    let nightly = scratch.sr("registry", &["lock", "--set", &dist, "--set", &no_local]);
    assert_eq!(nightly.status.code(), Some(0), "{}", text(&nightly.stderr));
    assert_eq!(
        text(&nightly.stdout),
        "subrosa.lock: moved toolchain build 1.100.0 to 1.101.0-nightly+2026-10-15\n"
    );
    assert_eq!(
        scratch.read("project/subrosa.lock"),
        toolchain_locked(
            "channel = \"nightly-2026-10-15\"\nrelease = \"1.101.0-nightly\"\ndate = \"2026-10-15\"\n\
             commit = \"7df81381d027710708209f36b98d11b1c88f8d2e\"\n\
             manifest = \"sha256:dca34741bcb5126567588eedd15432d8605928b0e6183447bac61a21be0a7b24\"\n"
        )
    );
    // With no channel, the newest stable release must meet `rust-version`.
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\nrust-version = \"1.100\"\n",
    );
    let newer = scratch.sr("registry", &["lock", "--set", &dist]);
    let stderr = text(&newer.stderr);
    let message = "error[SR2001]: `rust-version` 1.100.0 needs a newer release than stable 1.99.1\n";
    assert_eq!(
        (newer.status.code(), stderr.starts_with(message)),
        (Some(1), true),
        "{stderr}"
    );
    // A `rust-version` equal to the stable release holds.
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\nrust-version = \"1.99.1\"\n",
    );
    let equal = scratch.sr("registry", &["lock", "--set", &dist]);
    assert_eq!(
        (equal.status.code(), text(&equal.stdout)),
        (
            Some(0),
            "subrosa.lock: moved toolchain build 1.101.0-nightly+2026-10-15 to 1.99.1\n".to_owned()
        ),
        "{}",
        text(&equal.stderr)
    );
    // A dist without the `.sha256` file of a release, and one whose manifest cannot be opened, are SR6006, each with its
    // cause.
    let local = scratch.0.join("dist");
    let release = |channel: &str| {
        let manifest = format!("[package]\nname = \"app\"\n\n[toolchain]\nchannel = \"{channel}\"\n");
        scratch.write("project/subrosa.toml", &manifest);
        let output = scratch.sr("registry", &["lock", "--set", &format!("dist={}", local.display())]);
        (
            output.status.code(),
            text(&output.stderr).lines().next().unwrap_or_default().to_owned(),
        )
    };
    let (code, line) = release("1.99.0");
    assert_eq!(
        (
            code,
            line.starts_with("error[SR6006]: the dist `"),
            line.ends_with("` has no `channel-rust-1.99.0.toml.sha256`")
        ),
        (Some(1), true, true),
        "{line}"
    );
    #[cfg(unix)]
    {
        // The store holds no manifest of this digest, so subrosa reads the manifest.
        let digest = format!("{}  channel-rust-1.99.2.toml\n", "0".repeat(64));
        scratch.write("dist/channel-rust-1.99.2.toml.sha256", &digest);
        std::os::unix::fs::symlink("channel-rust-1.99.2.toml", local.join("channel-rust-1.99.2.toml")).unwrap();
        let (code, line) = release("1.99.2");
        assert_eq!(
            (
                code,
                line.starts_with("error[SR6006]: cannot read `"),
                line.contains("channel-rust-1.99.2.toml`: ")
            ),
            (Some(1), true, true),
            "{line}"
        );
    }
}

/// Contract: the lock of a domain that names a compiler records it in a `[toolchain.build]` of its own, as `subrosa.lock`
/// records that of the project. The domain takes the versions that its compiler builds, and the `rust-version` of a
/// member that uses a program of the domain gives its lock no solution. Another compiler of the domain is SR6008 for its
/// lock under `--locked`, and `sr update` moves the record and the versions to it.
/// Catches a domain that resolves for the compiler of the project, a compiler that no lock pins, and a lock of a domain
/// that changes with the `rust-version` of another one.
/// Oracle: the fixture manifests, with their SHA-256 from `shasum -a 256`, and the line of the index by hand.
#[test]
fn the_lock_of_a_domain_records_its_compiler() {
    let scratch = Scratch::new("domain-toolchain", "");
    let dist = crate::support::scratch::root().join("tests/fixtures/dist-next");
    let sr = |args: &[&str]| {
        let output = scratch.sr(
            "registry",
            &[args, &["--set", &format!("dist={}", dist.display())]].concat(),
        );
        (output.status.code(), text(&output.stdout), text(&output.stderr))
    };
    let declare = |channel: &str| {
        let root = "[workspace]\nmembers = [\"app\", \"gen\"]\n\n[domains.gen]\nmembers = [\"gen\"]\n";
        scratch.write("project/subrosa.toml", &format!("{root}toolchain = \"{channel}\"\n"));
    };
    let member = |name: &str, lines: &str| {
        let manifest = format!("[package]\nname = \"{name}\"\n{lines}\n[deps]\nalpha = \"1\"\n");
        scratch.write(&format!("project/{name}/subrosa.toml"), &manifest);
    };
    declare("nightly-2026-10-15");
    member("app", "");
    member("gen", "");
    // The stable release 1.100.0 does not build it, and the nightly 1.101.0 does.
    let newest = ALPHA_1_2.replace("\"yanked\":false", "\"yanked\":false,\"rust_version\":\"1.101\"");
    let index = scratch.read("registry/al/ph/alpha") + &newest;
    scratch.write("registry/al/ph/alpha", &index);
    let (code, stdout, stderr) = sr(&["lock"]);
    let added = "subrosa.lock: added toolchain build 1.100.0\n\
                 subrosa.lock: added alpha 1 1.1.0 (newer `1.2.0` needs rustc 1.101.0, above the build toolchain 1.100.0)\n\
                 subrosa.gen.lock: added toolchain build 1.101.0-nightly+2026-10-15\n\
                 subrosa.gen.lock: added alpha 1 1.2.0\n";
    assert_eq!((code, &*stdout), (Some(0), added), "{stderr}");
    let locked = scratch.read("project/subrosa.gen.lock");
    let october = "[toolchain.build]\nchannel = \"nightly-2026-10-15\"\nrelease = \"1.101.0-nightly\"\ndate = \"2026-10-15\"\n\
                   commit = \"7df81381d027710708209f36b98d11b1c88f8d2e\"\n\
                   manifest = \"sha256:dca34741bcb5126567588eedd15432d8605928b0e6183447bac61a21be0a7b24\"\n";
    assert!(locked.contains(october), "{locked}");

    member(
        "app",
        "rust-version = \"1.80\"\n\n[build-deps]\ngen = { artifact = \"bin\" }\n",
    );
    scratch.write("project/app/build.rs", "fn main() {}\n");
    scratch.write("project/gen/src/main.rs", "fn main() {}\n");
    let (code, _, stderr) = sr(&["lock"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(scratch.read("project/subrosa.lock").contains("\"msrv 1.80.0\""));
    assert_eq!(scratch.read("project/subrosa.gen.lock"), locked);

    declare("stable");
    let (code, _, stderr) = sr(&["lock", "--locked"]);
    let refusal = "error[SR6008]: `subrosa.gen.lock` needs a change, and `--locked` forbids it\n";
    assert!(code == Some(1) && stderr.starts_with(refusal), "{stderr}");
    let (code, stdout, stderr) = sr(&["update"]);
    let moved = "subrosa.gen.lock: moved toolchain build 1.101.0-nightly+2026-10-15 to 1.100.0\n\
                 subrosa.gen.lock: moved alpha 1 1.2.0 to 1.1.0 (newer `1.2.0` needs rustc 1.101.0, above the build toolchain 1.100.0)\n";
    assert_eq!((code, &*stdout), (Some(0), moved), "{stderr}");
}

/// Contract: the machine key `dist` takes the URL of a dist, such as a mirror, as it takes a
/// directory. `sr lock` GETs the channel manifest's `.sha256` at its rustup-style path, then the manifest. Verifies
/// SHA-256 and records the build toolchain. The store retains manifests by SHA-256. Fresh locks fetch only `.sha256`:
/// 91 bytes versus the 943 KB 1.99.1 manifest. The manifest of a date or of a complete version does not change, so a fresh
/// lock with it sends no request and works offline. `1.99` moves to each patch release, so each fresh lock asks for its
/// digest. Installation reuses manifests without requests. A manifest of other bytes is SR2004. Missing channel `.sha256` files (404) cause SR6006 naming dist and path. static.rust-lang.org
/// publishes one per manifest, and rustup requires it. Catches URLs treated as directories, incorrect manifest paths
/// or store names, missing stored manifests, and redundant GETs, such as one in each new worktree of a dated nightly.
/// Also catches a kept digest of `1.99`, omitted digest checks and 404 treated as request failure. Oracle: the fixture manifests and their
/// SHA-256 (`shasum -a 256`), and the log of the origin.
#[test]
fn a_lock_records_the_build_toolchain_from_a_dist_at_a_url() {
    let scratch = Scratch::new("toolchain-url", "");
    let fixtures = crate::support::scratch::root().join("tests/fixtures/dist");
    let manifest = fs::read(fixtures.join("channel-rust-stable.toml")).unwrap();
    let served = scratch.0.join("served");
    fs::create_dir_all(served.join("dist")).unwrap();
    fs::write(served.join("dist/channel-rust-stable.toml"), &manifest).unwrap();
    fs::copy(
        fixtures.join("channel-rust-stable.toml.sha256"),
        served.join("dist/channel-rust-stable.toml.sha256"),
    )
    .unwrap();
    let root = served.clone();
    let (url, log) = origin::origin(
        move |asked| match fs::read(root.join(asked.path.trim_start_matches('/'))) {
            Ok(bytes) => (200, Vec::new(), bytes),
            Err(_) => (404, Vec::new(), Vec::new()),
        },
    );
    let dist = format!("dist={url}/dist");
    let first = scratch.sr("registry", &["lock", "--set", &dist]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    assert_eq!(text(&first.stdout), "subrosa.lock: added toolchain build 1.99.1\n");
    let stable = toolchain_locked(
        "channel = \"stable\"\nrelease = \"1.99.1\"\ndate = \"2026-10-15\"\n\
         commit = \"58cf8f9c35b355199727627d07ae34a4e2846d67\"\n\
         manifest = \"sha256:325cf7c2e41279b82810dd5b019497cebb8e8a750cc7bd7071e4c73b135d3210\"\n",
    );
    assert_eq!(scratch.read("project/subrosa.lock"), stable);
    assert_eq!(
        origin::taken(&log),
        [
            "/dist/channel-rust-stable.toml 200",
            "/dist/channel-rust-stable.toml.sha256 200"
        ]
    );
    let kept = scratch
        .0
        .join("store/toolchains-v1/manifests/325cf7c2e41279b82810dd5b019497ce");
    assert!(fs::read(kept).unwrap() == manifest);
    // A fresh lock on the same store takes the manifest of the digest from the store.
    fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
    scratch.forget();
    let fresh = scratch.sr("registry", &["lock", "--set", &dist]);
    assert_eq!(fresh.status.code(), Some(0), "{}", text(&fresh.stderr));
    assert_eq!(scratch.read("project/subrosa.lock"), stable);
    assert_eq!(origin::taken(&log), ["/dist/channel-rust-stable.toml.sha256 200"]);
    // Two fresh locks of each channel, with the requests of each one. A lock that needs no request runs offline.
    fs::create_dir(served.join("dist/2026-10-15")).unwrap();
    let nightly = "release = \"1.101.0-nightly\"\ndate = \"2026-10-15\"\n\
                   commit = \"7df81381d027710708209f36b98d11b1c88f8d2e\"\n\
                   manifest = \"sha256:dca34741bcb5126567588eedd15432d8605928b0e6183447bac61a21be0a7b24\"\n";
    let release = "release = \"1.99.1\"\ndate = \"2026-10-15\"\n\
                   commit = \"58cf8f9c35b355199727627d07ae34a4e2846d67\"\n\
                   manifest = \"sha256:325cf7c2e41279b82810dd5b019497cebb8e8a750cc7bd7071e4c73b135d3210\"\n";
    for (channel, fixture, path, record, asked) in [
        (
            "nightly-2026-10-15",
            "2026-10-15/channel-rust-nightly.toml",
            "2026-10-15/channel-rust-nightly.toml",
            nightly,
            [&["", ".sha256"][..], &[]],
        ),
        (
            "1.99.1",
            "channel-rust-stable.toml",
            "channel-rust-1.99.1.toml",
            release,
            [&[".sha256"], &[]],
        ),
        (
            "1.99",
            "channel-rust-stable.toml",
            "channel-rust-1.99.toml",
            release,
            [&[".sha256"], &[".sha256"]],
        ),
    ] {
        for end in ["", ".sha256"] {
            let served = served.join(format!("dist/{path}{end}"));
            fs::copy(fixtures.join(format!("{fixture}{end}")), served).unwrap();
        }
        let manifest = format!("[package]\nname = \"app\"\n\n[toolchain]\nchannel = \"{channel}\"\n");
        scratch.write("project/subrosa.toml", &manifest);
        for asked in asked {
            fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
            scratch.forget();
            let mut args = vec!["lock", "--set", &dist];
            args.extend(asked.is_empty().then_some("--offline"));
            let output = scratch.sr("registry", &args);
            assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
            let locked = toolchain_locked(&format!("channel = \"{channel}\"\n{record}"));
            assert_eq!(scratch.read("project/subrosa.lock"), locked);
            let asked: Vec<String> = asked.iter().map(|end| format!("/dist/{path}{end} 200")).collect();
            assert_eq!(origin::taken(&log), asked);
        }
    }
    // A manifest whose bytes differ from its `.sha256` file is refused.
    let channel = |name: &str| {
        let manifest = format!("[package]\nname = \"app\"\n\n[toolchain]\nchannel = \"{name}\"\n");
        scratch.write("project/subrosa.toml", &manifest);
        let output = scratch.sr("registry", &["lock", "--set", &dist]);
        (output.status.code(), text(&output.stderr))
    };
    fs::write(served.join("dist/channel-rust-1.98.1.toml"), &manifest).unwrap();
    let named = "1".repeat(64);
    let line = format!("{named}  channel-rust-1.98.1.toml\n");
    fs::write(served.join("dist/channel-rust-1.98.1.toml.sha256"), line).unwrap();
    let (code, stderr) = channel("1.98.1");
    let message = format!(
        "error[SR2004]: the channel manifest `channel-rust-1.98.1.toml` of the dist has the SHA-256 \
         sha256:325cf7c2e41279b82810dd5b019497cebb8e8a750cc7bd7071e4c73b135d3210, and \
         `channel-rust-1.98.1.toml.sha256` names sha256:{named}\n"
    );
    assert_eq!((code, stderr.starts_with(&message)), (Some(1), true), "{stderr}");
    let (code, stderr) = channel("1.98.0");
    let message = format!("error[SR6006]: the dist `{url}/dist` has no `channel-rust-1.98.0.toml.sha256`\n");
    assert_eq!((code, stderr.starts_with(&message)), (Some(1), true), "{stderr}");
}

/// A version of `beta` newer than each of the fixture in its bucket.
const BETA_0_3_2: &str = concat!(
    r#"{"name":"beta","vers":"0.3.2","deps":[{"name":"alpha","req":"^1","features":[],"optional":false,"#,
    r#""default_features":true,"target":null,"kind":"normal"}],"cksum":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa8","#,
    r#""features":{},"yanked":false,"pubtime":"2026-01-04T00:00:00Z"}"#,
    "\n"
);

/// Contract: `sr update <package>` selects that package's newest allowed versions. Other
/// versions remain unchanged. `--precise` takes the version that it names, also an older one. `sr update` alone moves
/// each version. A prerelease that `--precise` names is `pinned`: `^1` takes `1.3.0-beta.1`, and the pin stays until
/// `sr update` names its package. A requirement that does not take the release of a pinned prerelease fails with
/// SR6010. `--precise` relaxes only the bucket of its version. An update resolves only each lock that holds its
/// package, and the next run reads the lock that it wrote. A package that no lock holds is SR6012, a version that no
/// requirement takes is SR6010, and `--precise` with no package is a usage error. Catches updates moving unnamed
/// packages or replaying locks, ignored pins, rejected prerelease pins, and pins lost on later resolves. Catches pins
/// satisfying requirements outside their release, ineffective pins accepted, and other buckets moving. Also catches
/// failures in domains without the pinned package and later runs retaining pre-write inputs. Oracle: the
/// fixture, read by hand.
#[test]
fn an_update_moves_only_what_it_names() {
    let scratch = Scratch::new("update", "beta = \"0.3\"\n");
    assert_eq!(scratch.sr("registry", &["lock"]).status.code(), Some(0));
    let alpha = scratch.read("registry/al/ph/alpha") + ALPHA_1_2;
    scratch.write("registry/al/ph/alpha", &alpha);
    let beta = scratch.read("registry/be/ta/beta") + BETA_0_3_2;
    scratch.write("registry/be/ta/beta", &beta);
    let update = |args: &[&str]| {
        let output = scratch.sr("registry", &[&["update"], args].concat());
        (output.status.code(), text(&output.stdout), text(&output.stderr))
    };
    let moved = |args: &[&str], expected: &str| {
        let (code, stdout, stderr) = update(args);
        assert_eq!((code, stdout.as_str()), (Some(0), expected), "{stderr}");
    };
    moved(&["alpha"], "subrosa.lock: moved alpha 1 1.1.0 to 1.2.0\n");
    // The next run reads the updated lock, though the update run read the old one first.
    let why = text(&scratch.sr("registry", &["why", "package", "alpha"]).stdout);
    assert!(why.starts_with("alpha 1: 1.2.0 in subrosa.lock\n"), "{why}");
    moved(
        &["alpha", "--precise", "1.0.0"],
        "subrosa.lock: moved alpha 1 1.2.0 to 1.0.0\n",
    );
    moved(
        &[],
        "subrosa.lock: moved alpha 1 1.0.0 to 1.2.0\nsubrosa.lock: moved beta 0.3 0.3.1 to 0.3.2\n",
    );
    let prerelease = ALPHA_1_2.replace("1.2.0", "1.3.0-beta.1").replace("a7\"", "a9\"");
    scratch.write("registry/al/ph/alpha", &(alpha + &prerelease));
    moved(
        &["alpha", "--precise", "1.3.0-beta.1"],
        "subrosa.lock: moved alpha 1 1.2.0 to 1.3.0-beta.1\n",
    );
    assert!(
        scratch
            .read("project/subrosa.lock")
            .contains("version = \"1.3.0-beta.1\"\npinned = true\n")
    );
    // A pinned prerelease goes only where a requirement takes its release: `~1.0` does not take `1.3.0`, so SR6010.
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nalpha = \"~1.0\"\nbeta = \"0.3\"\n",
    );
    let refused = scratch.sr("registry", &["lock"]);
    let first = text(&refused.stderr).lines().next().unwrap_or_default().to_owned();
    assert_eq!(
        (refused.status.code(), first.as_str()),
        (
            Some(1),
            "error[SR6010]: the requirements of `subrosa.lock` have no solution"
        )
    );
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\n",
    );
    moved(&["beta"], "");
    moved(&["alpha"], "subrosa.lock: moved alpha 1 1.3.0-beta.1 to 1.2.0\n");
    let failed = |args: &[&str]| {
        let (code, stdout, stderr) = update(args);
        assert_eq!(stdout, "");
        (code, stderr.lines().next().unwrap_or_default().to_owned())
    };
    assert_eq!(
        failed(&["nope"]),
        (Some(1), "error[SR6012]: no lock holds a record of `nope`".to_owned())
    );
    assert_eq!(
        failed(&["alpha", "--precise", "2.0.0"]),
        (
            Some(1),
            "error[SR6010]: the requirements of `subrosa.lock` take no `alpha 2.0.0`".to_owned()
        )
    );
    assert_eq!(failed(&["--precise", "1.0.0"]).0, Some(2));
    // `--precise` relaxes only the bucket of its version: `alpha 2` keeps `2.0.0` beside a newer `2.1.0`.
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nalpha = \"2\"\nbeta = \"0.3\"\n",
    );
    assert_eq!(scratch.sr("registry", &["lock"]).status.code(), Some(0));
    let two = ALPHA_1_2.replace("1.2.0", "2.1.0").replace("a7\"", "a0\"");
    scratch.write("registry/al/ph/alpha", &(scratch.read("registry/al/ph/alpha") + &two));
    moved(
        &["alpha", "--precise", "1.0.0"],
        "subrosa.lock: moved alpha 1 1.2.0 to 1.0.0\n",
    );
    // An update resolves only each lock that holds its package: the lock of `tools` takes no `alpha 1.1.0`.
    scratch.write(
        "project/subrosa.toml",
        "[workspace]\nmembers = [\"app\", \"tools\"]\n\n[domains.tools]\nmembers = [\"tools\"]\n",
    );
    scratch.write(
        "project/app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\n",
    );
    scratch.write(
        "project/tools/subrosa.toml",
        "[package]\nname = \"tools\"\n\n[deps]\ngamma = \"1\"\n",
    );
    assert_eq!(scratch.sr("registry", &["lock"]).status.code(), Some(0));
    moved(
        &["alpha", "--precise", "1.1.0"],
        "subrosa.lock: moved alpha 1 1.0.0 to 1.1.0\n",
    );
}

/// Contract: a policy change moves only the versions that the new policy
/// forbids. The age exempts each locked version, so `min-publish-age = "0"` moves nothing, also where newer versions
/// exist. `duplicates = "deny"` removes `alpha`'s second bucket. `beta` moves to `0.3.2`, whose edge accepts `alpha
/// 2`. `gamma` retains `1.0.0` despite newer `1.1.0`. Catches a policy change that drops the preferences of the lock,
/// and a preference held as a pin, which makes the duplicate a conflict. Oracle: the fixture, read by hand.
#[test]
fn a_policy_change_moves_only_what_it_forbids() {
    let deps = "alpha = \"2\"\nbeta = \"0.3\"\ngamma = \"1\"\n";
    let scratch = Scratch::new("policy", deps);
    assert_eq!(scratch.sr("registry", &["lock"]).status.code(), Some(0));
    let gamma = scratch.read("registry/ga/mm/gamma");
    for (file, line) in [
        ("al/ph/alpha", ALPHA_1_2.to_owned()),
        ("be/ta/beta", BETA_0_3_2.replace("^1", "^2")),
        ("ga/mm/gamma", gamma.replace("1.0.0", "1.1.0").replace("a6\"", "a9\"")),
    ] {
        let path = format!("registry/{file}");
        scratch.write(&path, &(scratch.read(&path) + &line));
    }
    let lock = |policy: &str| {
        let manifest = format!("[package]\nname = \"app\"\n\n[deps]\n{deps}\n[policy]\n{policy}");
        scratch.write("project/subrosa.toml", &manifest);
        let output = scratch.sr("registry", &["lock"]);
        (output.status.code(), text(&output.stdout))
    };
    assert_eq!(lock("min-publish-age = \"0\"\n"), (Some(0), String::new()));
    assert_eq!(
        lock("min-publish-age = \"0\"\nduplicates = \"deny\"\n"),
        (
            Some(0),
            "subrosa.lock: removed alpha 1 1.1.0\nsubrosa.lock: moved beta 0.3 0.3.1 to 0.3.2\n".to_owned()
        )
    );
}

/// Contract: unchecked lock bytes replay only while duplicate policy holds across records. File order
/// does not affect this check. Under `--locked`, two buckets of `alpha` that `duplicates = "deny"` forbids are
/// SR6016, also where `beta 0.3` stands between them. Only a plan checks the records: a lock resolves them again,
/// and SR6010 says that no solution keeps the policy. Catches a check that finds the records of one package only
/// where they are adjacent in the file, and a lock that refuses the records as a plan does. Oracle: the fixture and
/// the source tree rules, read by hand: `beta 0.3` requires `alpha ^1`, and the project requires `alpha 2`.
#[test]
fn a_plan_checks_the_duplicate_policy_in_any_order_of_the_lock() {
    let deps = "alpha = \"2\"\nbeta = \"0.3\"\n";
    let scratch = Scratch::new("forbidden", deps);
    assert_eq!(scratch.sr("registry", &["lock"]).status.code(), Some(0));
    // A hand edit denies each duplicate and puts `alpha 2` last.
    let manifest = format!("[package]\nname = \"app\"\n\n[deps]\n{deps}\n[policy]\nduplicates = \"deny\"\n");
    scratch.write("project/subrosa.toml", &manifest);
    let lock = scratch
        .read("project/subrosa.lock")
        .replace("\"deny-public\"", "\"deny\"");
    let (head, rest) = lock.split_once("\n[package.\"alpha 2\"]").unwrap();
    let (alpha, beta) = rest.split_once("\n[package.\"beta 0.3\"]").unwrap();
    let edited = format!("{head}\n[package.\"beta 0.3\"]{beta}\n[package.\"alpha 2\"]{alpha}");
    scratch.write("project/subrosa.lock", &edited);
    let fetched = scratch.sr("registry", &["fetch", "--locked", "--offline"]);
    let stderr = text(&fetched.stderr);
    assert_eq!(fetched.status.code(), Some(1), "{stderr}");
    let refused =
        "error[SR6016]: `subrosa.lock` holds records that do not solve together, and `--locked` forbids a change\n";
    assert!(stderr.starts_with(refused), "{stderr}");
    assert!(
        stderr.contains("= note: `subrosa.lock` holds `alpha 1` and `alpha 2`, which the duplicate policy forbids\n"),
        "{stderr}"
    );
    // A lock does not check the records as a plan does: it resolves, and no solution keeps the policy.
    let locked = scratch.sr("registry", &["lock", "--locked", "--offline"]);
    let stderr = text(&locked.stderr);
    let unsolved = "error[SR6010]: the requirements of `subrosa.lock` have no solution";
    assert_eq!(
        (locked.status.code(), stderr.lines().next()),
        (Some(1), Some(unsolved)),
        "{stderr}"
    );
}

/// Contract: two packages of one name from two sources are a duplicate, and each diagnostic of it names the source of
/// each package. Under the default policy, SR6004 names both. Under `duplicates = "deny"`, a lock that holds both
/// records is SR6016 under `--locked`, and a resolve is SR6010. Its fix lists the one bucket once, and that entry
/// resolves. Catches a message that gives versions alone ("0.3.1, 0.3.1"), and a lock check that compares the records
/// of one source only. Also catches a fix that the manifest refuses (SR1003). Oracle: the task of 2026-11-25 (a git
/// `rstypes 0.1.0` beside the one of the registry), and the text of a source in the identity of a record, by hand.
#[test]
fn a_duplicate_of_two_sources_names_each_source() {
    let scratch = Scratch::new("sources", "");
    let up = scratch.0.join("up");
    scratch.write("up/Cargo.toml", "[package]\nname = \"beta\"\nversion = \"0.3.1\"\n");
    scratch.write("up/src/lib.rs", "");
    git::run(&up, &["init", "-q"]);
    git::run(&up, &["add", "-A"]);
    git::run(&up, &["commit", "-q", "-m", "one"]);
    let url = git::file_url(&up);
    let git = format!("(git {url} branch main)");
    let deps = format!("beta = \"0.3\"\nbeta-git = {{ git = \"{url}\", branch = \"main\", package = \"beta\" }}\n");
    let manifest = |policy: &str| format!("[package]\nname = \"app\"\n\n[deps]\n{deps}{policy}");
    scratch.write("project/subrosa.toml", &manifest(""));
    let output = scratch.sr("registry", &["lock"]);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    let warned = format!(
        "warning[SR6004]: `beta` has 2 packages in the solution: 0.3.1, 0.3.1 {git}\n  \
         = note: `subrosa.toml` writes a requirement at `deps.beta`\n  \
         = note: `subrosa.toml` writes a requirement at `deps.beta-git`\n  \
         = help: allow it with `{{ package = \"beta\", buckets = [\"0.3\"], reason = \"…\" }}` in \
         `[policy.allow] duplicates`, or move each requirement to one source\n"
    );
    assert!(stderr.contains(&warned), "{stderr}");
    let deny = "\n[policy]\nduplicates = \"deny\"\n";
    scratch.write("project/subrosa.toml", &manifest(deny));
    let lock = scratch
        .read("project/subrosa.lock")
        .replace("\"deny-public\"", "\"deny\"");
    scratch.write("project/subrosa.lock", &lock);
    let fetched = scratch.sr("registry", &["fetch", "--locked", "--offline"]);
    let stderr = text(&fetched.stderr);
    let refused = format!(
        "error[SR6016]: `subrosa.lock` holds records that do not solve together, and `--locked` forbids a change\n  \
         = note: `subrosa.lock` holds `beta 0.3` and `beta 0.3 {git}`, which the duplicate policy forbids\n"
    );
    assert_eq!(
        (fetched.status.code(), stderr.starts_with(&refused)),
        (Some(1), true),
        "{stderr}"
    );
    fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
    let locked = scratch.sr("registry", &["lock"]);
    let stderr = text(&locked.stderr);
    let forbids = format!("`[policy] duplicates = \"deny\"` forbids `beta {git} 0.3.x` and `beta 0.3.x` together");
    let fix = "= help: allow it with `{ package = \"beta\", buckets = [\"0.3\"], reason = \"…\" }` in \
               `[policy.allow] duplicates`\n";
    assert_eq!(
        (locked.status.code(), stderr.contains(&forbids), stderr.contains(fix)),
        (Some(1), true, true),
        "{stderr}"
    );
    let allowed = "\n[[policy.allow.duplicates]]\npackage = \"beta\"\nbuckets = [\"0.3\"]\nreason = \"r\"\n";
    scratch.write("project/subrosa.toml", &manifest(&format!("{deny}{allowed}")));
    let output = scratch.sr("registry", &["lock"]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
}

/// Contract: retained locked versions absent from the index cause SR6018 and no lock write. Registry
/// removal never causes unrequested locked-version moves. `sr update` of the package moves it, and so does a merge
/// whose other side holds a listed version. Catches unreported removed-version moves, errors that updates cannot
/// clear, and errors for versions retained by one merge side. Oracle: the fixture, read by hand.
#[test]
fn a_locked_version_that_left_the_index_fails() {
    let scratch = Scratch::new("delisted", "beta = \"0.3\"\n");
    assert_eq!(scratch.sr("registry", &["lock"]).status.code(), Some(0));
    // The registry removes `beta 0.3.1`, and a new requirement makes the lock resolve again.
    let beta: String = (scratch.read("registry/be/ta/beta").lines())
        .filter(|line| !line.contains("\"vers\":\"0.3.1\""))
        .map(|line| format!("{line}\n"))
        .collect();
    scratch.write("registry/be/ta/beta", &beta);
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\ngamma = \"1\"\n",
    );
    let lock = scratch.read("project/subrosa.lock");
    let failed = scratch.sr("registry", &["lock"]);
    let stderr = text(&failed.stderr);
    assert_eq!(failed.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.starts_with("error[SR6018]: `beta 0.3.1` of `subrosa.lock` is no longer in the index of `crates-io`\n"),
        "{stderr}"
    );
    assert!(
        stderr.contains("help: check why the registry removed it, then run `sr update beta`"),
        "{stderr}"
    );
    assert_eq!(scratch.read("project/subrosa.lock"), lock);
    let update = scratch.sr("registry", &["update", "beta"]);
    assert_eq!(
        (update.status.code(), text(&update.stdout)),
        (
            Some(0),
            "subrosa.lock: moved beta 0.3 0.3.1 to 0.3.0\nsubrosa.lock: added gamma 1 1.0.0\n".to_owned()
        ),
        "{}",
        text(&update.stderr)
    );
    // A merge whose other side holds a listed version of the bucket takes it.
    let ours = format!("version = \"0.3.1\"\nsha256 = \"{}\"\n", checksum('5'));
    let theirs = format!("version = \"0.3.0\"\nsha256 = \"{}\"\n", checksum('4'));
    let conflicted = lock.replace(&ours, &format!("<<<<<<< ours\n{ours}=======\n{theirs}>>>>>>> theirs\n"));
    scratch.write("project/subrosa.lock", &conflicted);
    let merged = scratch.sr("registry", &["lock"]);
    assert_eq!(
        (merged.status.code(), text(&merged.stdout)),
        (
            Some(0),
            "subrosa.lock: moved beta 0.3 0.3.1 to 0.3.0\nsubrosa.lock: added gamma 1 1.0.0\n".to_owned()
        ),
        "{}",
        text(&merged.stderr)
    );
}

/// One package has one lock entry when an absolute dependency also reaches it by a relative path.
/// An extra separator after the root gave the same package two identities and caused SR6004.
#[test]
fn absolute_and_relative_dependencies_share_one_lock_entry() {
    let scratch = Scratch::new("absolute-deps", "");
    let root = scratch.0.to_str().unwrap().replace('\\', "/");
    scratch.write(
        "project/subrosa.toml",
        &format!(
            "[package]\nname = 'app'\n[deps]\nbase = {{ path = \"{root}/base\" }}\nclient = {{ path = \"{root}/client\" }}\n"
        ),
    );
    for (name, deps) in [
        ("base", ""),
        ("client", "[dependencies]\nbase = { path = '../base' }\n"),
    ] {
        scratch.write(
            &format!("{name}/Cargo.toml"),
            &format!("[package]\nname = '{name}'\nversion = '1.0.0'\nedition = '2024'\n{deps}"),
        );
        scratch.write(&format!("{name}/src/lib.rs"), "");
    }
    let output = scratch.sr("registry", &["lock"]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let lock = scratch.read("project/subrosa.lock");
    let entries: Vec<_> = lock.lines().filter(|line| line.starts_with("[package.")).collect();
    assert_eq!(
        entries,
        [
            format!("[package.\"base 1 (path {root}/base)\"]"),
            format!("[package.\"client 1 (path {root}/client)\"]"),
        ]
    );
}

/// Contract: `sr import` translates Cargo lock formats 1 to 4 into `subrosa.lock`, then locks the
/// project. Retains versions permitted by requirements. It reports each version of `Cargo.lock` that moves, and no
/// record of another source, such as a path package. A checksum of `Cargo.lock` that differs from the index is
/// SR6011, and the translated lock stays, so the next resolve fails too. No resolve reads `Cargo.lock`: with the lock
/// removed, the next one takes the newest versions. Moves report causes. Removed buckets have no
/// bindings. For at most eight moved versions, a solve with the Cargo version pinned supplies proof. Each duplicate
/// of the solution becomes an entry of `[policy.allow] duplicates` with the reason `imported`, and the lock holds it
/// with no reason. Once its duplicate is gone, an imported entry warns (SR6005), and the resolve goes
/// on. Catches imports selecting newest versions or omitting crates.io packages, unexplained moves, and proofs beyond
/// the cap. Catches path packages losing requirements, listing dev edges, or reporting as added. Catches accepted bad
/// checksums, resolves reading Cargo.lock, and duplicate warnings after import. Also catches locks omitting new
/// policy or keying entry reasons, and imported allowances failing after duplicates disappear. Oracle: the fixture,
/// read by hand.
#[test]
fn an_import_keeps_the_versions_of_cargo_lock() {
    let scratch = Scratch::new("import", "");
    let registry = "registry+https://github.com/rust-lang/crates.io-index";
    let entry = |name: &str, version: &str, checksum: &str| {
        format!(
            "\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"{registry}\"\nchecksum = \"{checksum}\"\n"
        )
    };
    let digit = |digit: char| format!("{}{digit}", "a".repeat(63));
    let app = "version = 3\n\n[[package]]\nname = \"app\"\nversion = \"0.0.0\"\n";
    // A path package is a record of no version of `Cargo.lock`, so it is no move.
    let local = "\n[[package]]\nname = \"local\"\nversion = \"0.1.0\"\n";
    let import = |cargo_lock: &str, deps: &str| {
        for file in ["subrosa.toml", "subrosa.lock"] {
            fs::remove_file(scratch.0.join("project").join(file)).unwrap_or_default();
        }
        scratch.write(
            "project/Cargo.toml",
            &format!(
                "[package]\nname = \"app\"\nedition = \"2021\"\npublish = false\n\n[dependencies]\nbeta = \"0.3\"\n{deps}"
            ),
        );
        scratch.write("project/Cargo.lock", cargo_lock);
        scratch.sr("registry", &["import"])
    };
    scratch.write("project/src/lib.rs", "");
    scratch.write(
        "vendor/local/Cargo.toml",
        "[package]\nname = \"local\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nalpha = \"1\"\n\n\
         [dev-dependencies]\ngamma = \"1\"\n",
    );
    scratch.write("vendor/local/src/lib.rs", "");
    // Cargo writes crates.io in two forms: the git index, and the sparse one.
    let old = [
        app,
        &entry("alpha", "1.0.0", &digit('1')),
        &entry("beta", "0.3.0", &digit('4')).replace(registry, "sparse+https://index.crates.io/"),
        local,
    ]
    .concat();
    let kept = import(&old, "local = { path = \"../vendor/local\" }\n");
    assert_eq!(
        (kept.status.code(), text(&kept.stdout)),
        (Some(0), "wrote subrosa.toml\nwrote subrosa.lock\n".to_owned()),
        "{}",
        text(&kept.stderr)
    );
    let older = locked("", false)
        .replace(
            &format!("1.1.0\"\nsha256 = \"{}", checksum('2')),
            &format!("1.0.0\"\nsha256 = \"{}", checksum('1')),
        )
        .replace(
            &format!("0.3.1\"\nsha256 = \"{}", checksum('5')),
            &format!("0.3.0\"\nsha256 = \"{}", checksum('4')),
        )
        .replace(
            " { key = \"deps.beta\", version = \"^0.3\" },\n]\n",
            " { key = \"deps.beta\", version = \"^0.3\" },\n { key = \"deps.local\", path = \"../vendor/local\" },\n]\n",
        )
        + "\n[package.\"local 0.1 (path ../vendor/local)\"]\nversion = \"0.1.0\"\nrequires = [\n \
           { key = \"deps.alpha\", version = \"^1\" },\n]\ndeps = [\n \"alpha\",\n]\n";
    assert_eq!(scratch.read("project/subrosa.lock"), older);
    // The inventory holds the member and each package that `Cargo.lock` holds, at its version. A member and a path
    // package take a package URL of Cargo too.
    let inventory = text(
        &scratch
            .sr("registry", &["query", "inventory", "cyclonedx", "--locked"])
            .stdout,
    );
    let purls: Vec<&str> = (inventory.split("\"purl\":\"").skip(1))
        .filter_map(|rest| rest.split('"').next())
        .collect();
    let expected = [
        "pkg:cargo/app@0.0.0",
        "pkg:cargo/alpha@1.0.0",
        "pkg:cargo/beta@0.3.0",
        "pkg:cargo/local@0.1.0",
    ];
    assert_eq!(purls, expected, "{inventory}");
    fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
    let fresh = scratch.sr("registry", &["lock"]);
    assert_eq!(
        text(&fresh.stdout),
        "subrosa.lock: added alpha 1 1.1.0\nsubrosa.lock: added beta 0.3 0.3.1\n\
         subrosa.lock: added local 0.1 (path ../vendor/local) 0.1.0\n",
        "{}",
        text(&fresh.stderr)
    );
    // A `Cargo.lock` with no version from crates-io is an import too, so a path package is no move.
    let paths = import(&[app, local].concat(), "local = { path = \"../vendor/local\" }\n");
    assert_eq!(
        text(&paths.stdout),
        "wrote subrosa.toml\nwrote subrosa.lock\nsubrosa.lock: added alpha 1 1.1.0\nsubrosa.lock: added beta 0.3 0.3.1\n",
        "{}",
        text(&paths.stderr)
    );

    let differs = [
        app,
        &entry("alpha", "1.0.0", &digit('1')),
        &entry("beta", "0.3.0", &"b".repeat(64)),
    ]
    .concat();
    let failed = import(&differs, "");
    let stderr = text(&failed.stderr);
    let message = "error[SR6011]: the checksum of `beta 0.3.0` in `subrosa.lock` differs from the index\n";
    assert_eq!(
        (failed.status.code(), stderr.contains(message)),
        (Some(1), true),
        "{stderr}"
    );
    assert_eq!(scratch.read("project/Cargo.lock"), differs);
    for file in ["subrosa.toml", "subrosa.lock"] {
        assert!(!scratch.0.join("project").join(file).exists(), "{file}");
    }

    // Format 1, with a version of `alpha` that `beta` does not take.
    let one = format!(
        "[[package]]\nname = \"alpha\"\nversion = \"2.0.0\"\nsource = \"{registry}\"\n\n\
         [[package]]\nname = \"beta\"\nversion = \"0.3.1\"\nsource = \"{registry}\"\n\n\
         [metadata]\n\"checksum alpha 2.0.0 ({registry})\" = \"{}\"\n\"checksum beta 0.3.1 ({registry})\" = \"{}\"\n",
        digit('3'),
        digit('5')
    );
    let moved = import(&one, "");
    assert_eq!(
        text(&moved.stdout),
        "wrote subrosa.toml\nwrote subrosa.lock\nsubrosa.lock: added alpha 1 1.1.0\nsubrosa.lock: removed alpha 2 2.0.0\n\
         \x20 no requirement or edge of the solution binds it\n",
        "{}",
        text(&moved.stderr)
    );
    assert_eq!(scratch.read("project/subrosa.lock"), locked("", false));

    // A version of `Cargo.lock` that a requirement does not take moves, and a solve with it pinned says why.
    let older = [
        app,
        &entry("alpha", "1.0.0", &digit('1')),
        &entry("beta", "0.3.1", &digit('5')),
    ]
    .concat();
    let moved = import(&older, "alpha = \"1.1\"\n");
    assert_eq!(
        text(&moved.stdout),
        "wrote subrosa.toml\nwrote subrosa.lock\nsubrosa.lock: moved alpha 1 1.0.0 to 1.1.0\n\
         \x20 Because no version of `alpha` matches `^1.1` (`1.1.0` is not the pinned `1.0.0`), the requirements have no \
         solution.\n",
        "{}",
        text(&moved.stderr)
    );
    // At most 8 moved versions get the proof of their cause: the ninth move has none.
    let (mut cargo_lock, mut deps) = (app.to_owned(), String::new());
    let mut expected =
        "wrote subrosa.toml\nwrote subrosa.lock\nsubrosa.lock: added alpha 1 1.1.0\nsubrosa.lock: added beta 0.3 0.3.1\n"
            .to_owned();
    for n in 1..=9 {
        let name = format!("p{n}");
        let line = |version: &str, last: char| {
            format!(
                "{{\"name\":\"{name}\",\"vers\":\"{version}\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\
                 \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
                digit(last)
            )
        };
        scratch.write(
            &format!("registry/2/{name}"),
            &(line("1.0.0", '1') + &line("1.1.0", '2')),
        );
        cargo_lock += &entry(&name, "1.0.0", &digit('1'));
        writeln!(deps, "{name} = \"1.1\"").unwrap();
        writeln!(expected, "subrosa.lock: moved {name} 1 1.0.0 to 1.1.0").unwrap();
        if n <= 8 {
            writeln!(
                expected,
                "  Because no version of `{name}` matches `^1.1` (`1.1.0` is not the pinned `1.0.0`), the \
                 requirements have no solution."
            )
            .unwrap();
        }
    }
    let capped = import(&cargo_lock, &deps);
    assert_eq!(text(&capped.stdout), expected, "{}", text(&capped.stderr));

    // A duplicate of the solution becomes an entry, and the lock holds the new policy, so `--locked` passes.
    let two = [
        app,
        &entry("alpha", "1.0.0", &digit('1')),
        &entry("alpha", "2.0.0", &digit('3')),
        &entry("beta", "0.3.0", &digit('4')),
    ]
    .concat();
    let duplicate = import(&two, "alpha = \"2\"\n");
    assert_eq!(
        (duplicate.status.code(), text(&duplicate.stderr).contains("SR6004")),
        (Some(0), false),
        "{}",
        text(&duplicate.stderr)
    );
    let allowed =
        "\n[[policy.allow.duplicates]]\npackage = \"alpha\"\nbuckets = [\"1\", \"2\"]\nreason = \"imported\"\n";
    assert!(
        scratch.read("project/subrosa.toml").ends_with(allowed),
        "{}",
        scratch.read("project/subrosa.toml")
    );
    let replay = scratch.sr("registry", &["lock", "--locked"]);
    assert_eq!(replay.status.code(), Some(0), "{}", text(&replay.stderr));
    // The lock holds no reason, which changes no answer, so an edit of the reason replays.
    let manifest = scratch.read("project/subrosa.toml");
    scratch.write(
        "project/subrosa.toml",
        &manifest.replace("reason = \"imported\"", "reason = \"two majors\""),
    );
    let replay = scratch.sr("registry", &["lock", "--locked"]);
    assert_eq!(replay.status.code(), Some(0), "{}", text(&replay.stderr));
    // An imported entry whose duplicate is gone warns, and the resolve goes on.
    scratch.write("project/subrosa.toml", &manifest.replace("alpha = \"2\"\n", ""));
    let gone = scratch.sr("registry", &["lock"]);
    let warning = "warning[SR6005]: the entry of `alpha` in `[policy.allow] duplicates` names a bucket that no \
                   solution holds: 2\n";
    assert_eq!(
        (
            gone.status.code(),
            text(&gone.stdout),
            text(&gone.stderr).starts_with(warning)
        ),
        (Some(0), "subrosa.lock: removed alpha 2 2.0.0\n".to_owned(), true),
        "{}",
        text(&gone.stderr)
    );
}

/// Contract: `sr query inventory <format>` writes the document of the lock of a domain, from the lock alone. Each
/// registry and git package has a package URL: crates.io by name and version, an alternative registry with the URL of
/// its index, and a git source with its repository and revision. A path package has no package URL: the GitHub
/// snapshot leaves it out, and CycloneDX names it by its identity in the lock. CycloneDX and SPDX give a member and a
/// path package `pkg:cargo/<name>@<version>`, because Grype takes the ecosystem of a package from its package URL,
/// and matched an SPDX member with none to advisories of npm and PyPI (2026-12-02). Each package names its lock. Each
/// member is a root. A requirement of a member makes a package direct. Only a package that `[test-deps]` alone reach
/// is development only. A build dependency keeps runtime scope, and so does `eta`, which `[test-deps]` and the edge
/// of a path package reach. `SOURCE_DATE_EPOCH` sets the time of a document. In GitHub Actions, the snapshot names
/// the commit, its ref, and the job, and the detector names its URL, as the API requires. Catches a snapshot that
/// GitHub refuses for want of one of them, a CycloneDX document with no serial number, which the attest action of
/// GitHub refuses, an inventory that reads the index for a lock that holds its inputs (SR7007 on an empty store with
/// no network), a source identity lost from a package URL, a test dependency in runtime scope, a build dependency or
/// a package that runtime reaches in development scope, a path package with the URL of a crates.io package or left
/// out, and edges left out. Oracle: the GitHub dependency submission API, CycloneDX 1.6, and SPDX 2.3, read by hand
/// over the fixture and the lock that `sr lock` writes.
#[test]
fn an_inventory_names_each_locked_package_for_dependency_tools() {
    /// One expected item: its name, version, package URL, checksum digit, whether a requirement binds it, whether it
    /// is development only, and the places of the items that its edges bind.
    struct Expected {
        name: &'static str,
        version: &'static str,
        purl: Option<String>,
        digit: Option<char>,
        direct: bool,
        development: bool,
        deps: &'static [usize],
    }
    let scratch = Scratch::new("inventory", "");
    let (url, _log) = sparse(scratch.0.join("registry"));
    let line = |name: &str, digit: char| {
        format!(
            r#"{{"name":"{name}","vers":"1.0.0","deps":[],"cksum":"{}","features":{{}},"yanked":false,"pubtime":"2026-01-01T00:00:00Z"}}{}"#,
            checksum(digit),
            "\n"
        )
    };
    scratch.write("registry/corp/config.json", &scratch.read("registry/config.json"));
    scratch.write("registry/corp/de/lt/delta", &line("delta", '8'));
    scratch.write("registry/ze/ta/zeta", &line("zeta", '9'));
    scratch.write("registry/3/e/eta", &line("eta", '3'));
    let up = scratch.0.join("up");
    scratch.write("up/Cargo.toml", "[package]\nname = \"epsilon\"\nversion = \"1.0.0\"\n");
    scratch.write("up/src/lib.rs", "");
    git::run(&up, &["init", "-q"]);
    git::run(&up, &["add", "-A"]);
    git::run(&up, &["commit", "-q", "-m", "one"]);
    let (revision, repository) = (git::run(&up, &["rev-parse", "HEAD"]), git::file_url(&up));
    scratch.write(
        "vendor/local/Cargo.toml",
        "[package]\nname = \"local\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\neta = \"1\"\n",
    );
    scratch.write("vendor/local/src/lib.rs", "");
    scratch.write(
        "project/subrosa.toml",
        &format!(
            "[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\ndelta = {{ registry = \"corp\", version = \"1\" }}\n\
             epsilon = {{ git = \"{repository}\", branch = \"main\" }}\nlocal = {{ path = \"../vendor/local\" }}\n\n\
             [test-deps]\neta = \"1\"\ngamma = \"1\"\n\n[build-deps]\nzeta = \"1\"\n\n\
             [registries]\ncorp = {{ index = \"sparse+{url}/corp/\" }}\n"
        ),
    );
    let locked = scratch.sr("registry", &["lock"]);
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    let run = |format: &str| {
        let output = scratch.sr_with(
            "registry",
            &["query", "inventory", format, "--locked"],
            &[
                ("SOURCE_DATE_EPOCH", "1767225600"),
                ("GITHUB_SHA", "0123456789abcdef0123456789abcdef01234567"),
                ("GITHUB_REF", "refs/heads/main"),
                ("GITHUB_RUN_ID", "7"),
                ("GITHUB_WORKFLOW", "Dependencies"),
                ("GITHUB_JOB", "submit"),
            ],
        );
        assert_eq!(output.status.code(), Some(0), "{format}: {}", text(&output.stderr));
        text(&output.stdout)
    };
    let cargo = |name: &str, version: &str| Some(format!("pkg:cargo/{name}@{version}"));
    let item = |name, version, purl, digit, direct, development, deps| Expected {
        name,
        version,
        purl,
        digit,
        direct,
        development,
        deps,
    };
    let items = [
        item("alpha", "1.1.0", cargo("alpha", "1.1.0"), Some('2'), false, false, &[]),
        item("beta", "0.3.1", cargo("beta", "0.3.1"), Some('5'), true, false, &[0]),
        item(
            "delta",
            "1.0.0",
            Some(format!("pkg:cargo/delta@1.0.0?repository_url={url}/corp")),
            Some('8'),
            true,
            false,
            &[],
        ),
        item(
            "epsilon",
            "1.0.0",
            Some(format!(
                "pkg:cargo/epsilon@1.0.0?vcs_url=git%2B{repository}%40{revision}"
            )),
            None,
            true,
            false,
            &[],
        ),
        item("eta", "1.0.0", cargo("eta", "1.0.0"), Some('3'), true, false, &[]),
        item("gamma", "1.0.0", cargo("gamma", "1.0.0"), Some('6'), true, true, &[]),
        item("local", "0.1.0", None, None, true, false, &[4]),
        item("zeta", "1.0.0", cargo("zeta", "1.0.0"), Some('9'), true, false, &[]),
    ];
    // Each item that a requirement of `app` binds, in the order of the lock, and whether only `[test-deps]` bind it.
    let app: [(usize, bool); 7] = [
        (1, false),
        (2, false),
        (3, false),
        (4, true),
        (5, true),
        (6, false),
        (7, false),
    ];
    let reference =
        |at: usize| (items[at].purl.clone()).unwrap_or_else(|| "local 0.1 (path ../vendor/local)".to_owned());
    let quoted = |places: &mut dyn Iterator<Item = usize>| {
        format!(
            "[{}]",
            places
                .map(|at| format!("\"{}\"", reference(at)))
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    let version = env!("CARGO_PKG_VERSION");
    let resolved: Vec<String> = (items.iter())
        .filter_map(|item| {
            let purl = item.purl.as_ref()?;
            let relationship = if item.direct { "direct" } else { "indirect" };
            let scope = if item.development { "development" } else { "runtime" };
            let deps = quoted(&mut item.deps.iter().copied().filter(|&at| items[at].purl.is_some()));
            Some(format!(
                r#""{purl}":{{"package_url":"{purl}","relationship":"{relationship}","scope":"{scope}","dependencies":{deps}}}"#
            ))
        })
        .collect();
    let github = format!(
        r#"{{"version":0,"detector":{{"name":"sr","version":"{version}","url":"https://github.com/rebasedinc/subrosa"}},"sha":"0123456789abcdef0123456789abcdef01234567","ref":"refs/heads/main","job":{{"id":"7","correlator":"Dependencies submit"}},"scanned":"2026-01-01T00:00:00Z","manifests":{{"subrosa.lock":{{"name":"subrosa.lock","file":{{"source_location":"subrosa.lock"}},"resolved":{{{}}}}}}}}}"#,
        resolved.join(",")
    );
    assert_eq!(run("github"), format!("{github}\n"));
    let hex = |item: &Expected, form: &dyn Fn(String) -> String| {
        (item.digit).map_or_else(String::new, |digit| form(checksum(digit)))
    };
    let components: Vec<String> = (items.iter().enumerate())
        .map(|(at, item)| {
            let scope = if item.development { "excluded" } else { "required" };
            let hashes = hex(item, &|hex| {
                format!(r#","hashes":[{{"alg":"SHA-256","content":"{hex}"}}]"#)
            });
            let purl = (item.purl.clone()).unwrap_or_else(|| format!("pkg:cargo/{}@{}", item.name, item.version));
            let lock = r#"[{"name":"subrosa:lock","value":"subrosa.lock"}]"#;
            format!(
                r#"{{"type":"library","bom-ref":"{}","name":"{}","version":"{}","scope":"{scope}"{hashes},"purl":"{purl}","properties":{lock}}}"#,
                reference(at),
                item.name,
                item.version
            )
        })
        .collect();
    let mut dependencies = vec![
        r#"{"ref":"subrosa.lock","dependsOn":["app (member)"]}"#.to_owned(),
        format!(
            r#"{{"ref":"app (member)","dependsOn":{}}}"#,
            quoted(&mut app.iter().map(|(at, _)| *at))
        ),
    ];
    for (at, item) in items.iter().enumerate() {
        dependencies.push(format!(
            r#"{{"ref":"{}","dependsOn":{}}}"#,
            reference(at),
            quoted(&mut item.deps.iter().copied())
        ));
    }
    let cyclonedx = numbered(&format!(
        r#"{{"bomFormat":"CycloneDX","specVersion":"1.6","version":1,"metadata":{{"tools":{{"components":[{{"type":"application","bom-ref":"sr","name":"sr","version":"{version}"}}]}},"component":{{"type":"application","bom-ref":"subrosa.lock","name":"subrosa.lock","components":[{{"type":"application","bom-ref":"app (member)","name":"app","purl":"pkg:cargo/app"}}]}}}},"components":[{}],"dependencies":[{}]}}"#,
        components.join(","),
        dependencies.join(",")
    ));
    assert_eq!(run("cyclonedx"), format!("{cyclonedx}\n"));
    let packages: Vec<String> = (items.iter().enumerate())
        .map(|(at, item)| {
            let checksums = hex(item, &|hex| {
                format!(r#","checksums":[{{"algorithm":"SHA256","checksumValue":"{hex}"}}]"#)
            });
            let purl = (item.purl.clone()).unwrap_or_else(|| format!("pkg:cargo/{}@{}", item.name, item.version));
            let refs = format!(
                r#","externalRefs":[{{"referenceCategory":"PACKAGE-MANAGER","referenceType":"purl","referenceLocator":"{purl}"}}]"#
            );
            let notes = format!(
                r#","annotations":[{{"annotationDate":"2026-01-01T00:00:00Z","annotationType":"OTHER","annotator":"Tool: sr-{version}","comment":"lock: subrosa.lock"}}]"#
            );
            format!(
                r#"{{"name":"{}","SPDXID":"SPDXRef-Package-{at}","versionInfo":"{}","downloadLocation":"NOASSERTION","filesAnalyzed":false{checksums}{refs}{notes}}}"#,
                item.name, item.version
            )
        })
        .collect();
    let relationship = |from: &str, kind: &str, to: &str| {
        format!(r#"{{"spdxElementId":"{from}","relationshipType":"{kind}","relatedSpdxElement":"{to}"}}"#)
    };
    let mut relationships: Vec<String> = (app.iter())
        .map(|&(at, test)| match test {
            true => relationship(
                &format!("SPDXRef-Package-{at}"),
                "DEV_DEPENDENCY_OF",
                "SPDXRef-Member-0",
            ),
            false => relationship("SPDXRef-Member-0", "DEPENDS_ON", &format!("SPDXRef-Package-{at}")),
        })
        .collect();
    for (at, item) in items.iter().enumerate() {
        for dep in item.deps {
            relationships.push(relationship(
                &format!("SPDXRef-Package-{at}"),
                "DEPENDS_ON",
                &format!("SPDXRef-Package-{dep}"),
            ));
        }
    }
    // The namespace is the BLAKE3 of the document with no namespace.
    let spdx = |namespace: &str| {
        format!(
            r#"{{"spdxVersion":"SPDX-2.3","dataLicense":"CC0-1.0","SPDXID":"SPDXRef-DOCUMENT","name":"subrosa.lock"{namespace},"creationInfo":{{"created":"2026-01-01T00:00:00Z","creators":["Tool: sr-{version}"]}},"documentDescribes":["SPDXRef-Member-0"],"packages":[{{"name":"app","SPDXID":"SPDXRef-Member-0","downloadLocation":"NOASSERTION","filesAnalyzed":false,"externalRefs":[{{"referenceCategory":"PACKAGE-MANAGER","referenceType":"purl","referenceLocator":"pkg:cargo/app"}}]}},{}],"relationships":[{}]}}"#,
            packages.join(","),
            relationships.join(",")
        )
    };
    let body = subrosa::digest::B3::of(spdx("").as_bytes()).hex().digits(64).to_owned();
    let document = spdx(&format!(r#","documentNamespace":"urn:sr:spdx:{body}""#));
    assert_eq!(run("spdx"), format!("{document}\n"));
    // JSON mode gives each document as the member `document` of an `inventory` record.
    let json = scratch.sr_with(
        "registry",
        &["query", "inventory", "cyclonedx", "--locked", "--format", "json"],
        &[("SOURCE_DATE_EPOCH", "1767225600")],
    );
    let record = format!(r#"{{"type":"inventory","format":"cyclonedx","file":"subrosa.lock","document":{cyclonedx}}}"#);
    assert!(
        text(&json.stdout).lines().any(|line| line == record),
        "{}",
        text(&json.stdout)
    );
    let wrong = scratch.sr_with(
        "registry",
        &["query", "inventory", "spdx"],
        &[("SOURCE_DATE_EPOCH", "soon")],
    );
    let refused = "error[SR1016]: `SOURCE_DATE_EPOCH` is no count of seconds since the Unix epoch: `soon`";
    assert!(text(&wrong.stderr).starts_with(refused), "{}", text(&wrong.stderr));
    // A lock that holds its inputs gives its document with no store and no index, as for `sr fetch`.
    for dir in ["store", "registry"] {
        fs::remove_dir_all(scratch.0.join(dir)).unwrap();
    }
    assert_eq!(run("github"), format!("{github}\n"));
}

/// Contract: the document of a domain names each member of another domain that its members name, and the closure of
/// that member in the lock of its own domain, because the build of the domain links them. Such a member is a component
/// that the GitHub snapshot leaves out, and that no lock holds. An item names only the lock that holds it. Its
/// `[test-deps]` are no part of the closure. A dependency tool reads one document from a file, so the output is one
/// document of each lock, and `--lock` gives the document of one lock. A `--lock` that names no lock fails before a
/// resolve writes a lock. Catches a document that names neither a member of another domain that it reaches nor the
/// closure of that member, so a scanner of that document alone misses them. Catches the documents of two locks on two
/// lines, which OSV-Scanner and Grype refuse. Oracle: CycloneDX 1.6 and the GitHub dependency submission API, by hand
/// over the fixture: `lib` takes `beta` 0.3.1, which takes `alpha` 1.1.0, and `gamma` only in `[test-deps]`.
#[test]
fn the_document_of_a_domain_names_each_member_that_it_reaches_and_its_closure() {
    let scratch = Scratch::new("joined", "");
    scratch.write(
        "project/subrosa.toml",
        "[workspace]\nmembers = [\"lib\", \"fz\"]\n\n[domains.fz]\nmembers = [\"fz\"]\n",
    );
    scratch.write(
        "project/lib/subrosa.toml",
        "[package]\nname = \"lib\"\nversion = \"0.2.0\"\n\n[deps]\nbeta = \"0.3\"\n\n[test-deps]\ngamma = \"1\"\n",
    );
    scratch.write(
        "project/fz/subrosa.toml",
        "[package]\nname = \"fz\"\n\n[deps]\nlib = true\n",
    );
    let locked = scratch.sr("registry", &["lock"]);
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    let inventory = |args: &[&str]| {
        let args = [&["query", "inventory"][..], args].concat();
        let output = scratch.sr_with("registry", &args, &[("SOURCE_DATE_EPOCH", "1767225600")]);
        (output.status.code(), text(&output.stdout), text(&output.stderr))
    };
    // A `--lock` that names no lock fails before any resolve writes a lock.
    fs::remove_file(scratch.0.join("project/subrosa.fz.lock")).unwrap();
    let (code, _, stderr) = inventory(&["cyclonedx", "--lock", "other.lock"]);
    let unknown = "error[SR0004]: `other.lock` is not a valid value for `--lock`";
    assert_eq!((code, stderr.starts_with(unknown)), (Some(2), true), "{stderr}");
    assert!(!scratch.0.join("project/subrosa.fz.lock").exists());
    let locked = scratch.sr("registry", &["lock"]);
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    // One document, of each lock or of the lock that `--lock` names.
    let document = |args: &[&str]| {
        let (code, stdout, stderr) = inventory(&[args, &["--locked"][..]].concat());
        assert_eq!((code, stdout.lines().count()), (Some(0), 1), "{args:?}: {stderr}");
        stdout.trim_end().to_owned()
    };
    let fz = |format: &str| document(&[format, "--lock", "subrosa.fz.lock"]);
    let (version, beta, alpha) = (
        env!("CARGO_PKG_VERSION"),
        "pkg:cargo/beta@0.3.1",
        "pkg:cargo/alpha@1.1.0",
    );
    let lock = |files: &[&str]| {
        let properties: Vec<String> = (files.iter())
            .map(|file| format!(r#"{{"name":"subrosa:lock","value":"{file}"}}"#))
            .collect();
        format!(r#","properties":[{}]"#, properties.join(","))
    };
    let library = |(name, version, digit): (&str, &str, char), scope: &str, files: &[&str]| {
        format!(
            r#"{{"type":"library","bom-ref":"pkg:cargo/{name}@{version}","name":"{name}","version":"{version}","scope":"{scope}","hashes":[{{"alg":"SHA-256","content":"{}"}}],"purl":"pkg:cargo/{name}@{version}"{}}}"#,
            checksum(digit),
            lock(files)
        )
    };
    // An item of the lock of `lib` names that lock alone, also in the document of `fz`.
    let root = ["subrosa.lock"];
    let cyclonedx = numbered(&format!(
        r#"{{"bomFormat":"CycloneDX","specVersion":"1.6","version":1,"metadata":{{"tools":{{"components":[{{"type":"application","bom-ref":"sr","name":"sr","version":"{version}"}}]}},"component":{{"type":"application","bom-ref":"subrosa.fz.lock","name":"subrosa.fz.lock","components":[{{"type":"application","bom-ref":"fz (member)","name":"fz","purl":"pkg:cargo/fz"}}]}}}},"components":[{{"type":"library","bom-ref":"lib (member)","name":"lib","version":"0.2.0","scope":"required","purl":"pkg:cargo/lib@0.2.0"}},{},{}],"dependencies":[{{"ref":"subrosa.fz.lock","dependsOn":["fz (member)"]}},{{"ref":"fz (member)","dependsOn":["lib (member)"]}},{{"ref":"lib (member)","dependsOn":["{beta}"]}},{{"ref":"{beta}","dependsOn":["{alpha}"]}},{{"ref":"{alpha}","dependsOn":[]}}]}}"#,
        library(("beta", "0.3.1", '5'), "required", &root),
        library(("alpha", "1.1.0", '2'), "required", &root)
    ));
    assert_eq!(fz("cyclonedx"), cyclonedx);
    let github = format!(
        r#"{{"version":0,"detector":{{"name":"sr","version":"{version}","url":"https://github.com/rebasedinc/subrosa"}},"scanned":"2026-01-01T00:00:00Z","manifests":{{"subrosa.fz.lock":{{"name":"subrosa.fz.lock","file":{{"source_location":"subrosa.fz.lock"}},"resolved":{{"{beta}":{{"package_url":"{beta}","relationship":"indirect","scope":"runtime","dependencies":["{alpha}"]}},"{alpha}":{{"package_url":"{alpha}","relationship":"indirect","scope":"runtime","dependencies":[]}}}}}}}}}}"#
    );
    assert_eq!(fz("github"), github);
    // With no `--lock`, one document holds each lock: each member, and each package once, with each lock that holds
    // it. `fz` names `lib`, a member of the document.
    let gamma = "pkg:cargo/gamma@1.0.0";
    let merged = numbered(&format!(
        r#"{{"bomFormat":"CycloneDX","specVersion":"1.6","version":1,"metadata":{{"tools":{{"components":[{{"type":"application","bom-ref":"sr","name":"sr","version":"{version}"}}]}},"component":{{"type":"application","bom-ref":"subrosa.lock","name":"subrosa.lock","components":[{{"type":"application","bom-ref":"lib (member)","name":"lib","version":"0.2.0","purl":"pkg:cargo/lib@0.2.0"}},{{"type":"application","bom-ref":"fz (member)","name":"fz","purl":"pkg:cargo/fz"}}]}}}},"components":[{},{},{}],"dependencies":[{{"ref":"subrosa.lock","dependsOn":["lib (member)","fz (member)"]}},{{"ref":"lib (member)","dependsOn":["{beta}","{gamma}"]}},{{"ref":"fz (member)","dependsOn":["lib (member)"]}},{{"ref":"{alpha}","dependsOn":[]}},{{"ref":"{beta}","dependsOn":["{alpha}"]}},{{"ref":"{gamma}","dependsOn":[]}}]}}"#,
        library(("alpha", "1.1.0", '2'), "required", &root),
        library(("beta", "0.3.1", '5'), "required", &root),
        library(("gamma", "1.0.0", '6'), "excluded", &root)
    ));
    assert_eq!(document(&["cyclonedx"]), merged);
    let resolved = format!(
        r#""subrosa.lock":{{"name":"subrosa.lock","file":{{"source_location":"subrosa.lock"}},"resolved":{{"{alpha}":{{"package_url":"{alpha}","relationship":"indirect","scope":"runtime","dependencies":[]}},"{beta}":{{"package_url":"{beta}","relationship":"direct","scope":"runtime","dependencies":["{alpha}"]}},"{gamma}":{{"package_url":"{gamma}","relationship":"direct","scope":"development","dependencies":[]}}}}}}"#
    );
    let snapshot = github.replace(r#""manifests":{"#, &format!(r#""manifests":{{{resolved},"#));
    assert_eq!(document(&["github"]), snapshot);
}

/// Contract: the inventory holds each package of the root `Cargo.lock` that a scanner of that file and Dependabot read,
/// so no advisory of a package that Cargo locks is hidden (owner, 2026-12-02). A package that no edge of a solution
/// binds, as one of an optional edge that no feature enables, is marked unbound, and no runtime reaches it: CycloneDX
/// scope `excluded`, GitHub scope `development`. With `[toolchain] targets`, such a package can be built on another
/// platform, so it is no unbound package. Catches an inventory of the solution
/// alone, which hid the advisories of 7 packages of rustls and one of clap (2026-12-02). Oracle: the package list of
/// the `Cargo.lock` of the fixture, written by hand: `alpha` and `beta`, which `sr lock` binds, and `ghost`, which it
/// does not.
#[test]
fn an_inventory_holds_each_package_of_the_cargo_lock() {
    let scratch = Scratch::new("unbound", "beta = \"0.3\"\n");
    let locked = scratch.sr("registry", &["lock"]);
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    let registry = "registry+https://github.com/rust-lang/crates.io-index";
    let package = |name: &str, version: &str, digit: char, deps: &str| {
        format!(
            "\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"{registry}\"\nchecksum = \"{}\"\n{deps}",
            checksum(digit)
        )
    };
    scratch.write(
        "project/Cargo.lock",
        &[
            "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n",
            "\n[[package]]\nname = \"app\"\nversion = \"0.0.0\"\ndependencies = [\n \"beta\",\n]\n",
            &package("alpha", "1.1.0", '2', ""),
            &package("beta", "0.3.1", '5', "dependencies = [\n \"alpha\",\n]\n"),
            &package("ghost", "2.0.0", '7', ""),
        ]
        .concat(),
    );
    let output = scratch.sr("registry", &["query", "inventory", "cyclonedx", "--locked"]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    let components = stdout.split(r#""components":["#).nth(3).unwrap_or_default();
    let purls: Vec<&str> = (components.split(r#""purl":""#).skip(1))
        .filter_map(|rest| rest.split('"').next())
        .collect();
    assert_eq!(
        purls,
        ["pkg:cargo/alpha@1.1.0", "pkg:cargo/beta@0.3.1", "pkg:cargo/ghost@2.0.0"],
        "{stdout}"
    );
    let ghost = format!(
        r#"{{"type":"library","bom-ref":"pkg:cargo/ghost@2.0.0","name":"ghost","version":"2.0.0","scope":"excluded","hashes":[{{"alg":"SHA-256","content":"{}"}}],"purl":"pkg:cargo/ghost@2.0.0","properties":[{{"name":"subrosa:lock","value":"Cargo.lock"}},{{"name":"subrosa:unbound","value":"true"}}]}}"#,
        checksum('7')
    );
    assert!(stdout.contains(&ghost), "{stdout}");
    // With `[toolchain] targets`, the lock covers those targets alone, and `ghost` can be a package of another platform.
    // The cfgs of the target come from the pinned toolchain.
    scratch.write(
        "project/subrosa.toml",
        &format!(
            "[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\n\n[toolchain]\nchannel = \"{}\"\n\
             targets = [\"x86_64-unknown-linux-gnu\"]\n",
            pinned::channel()
        ),
    );
    let mut command = scratch.command("registry", &["query", "inventory", "cyclonedx"]);
    for (key, value) in pinned::keys(pinned::channel(), pinned::sysroot()) {
        command.args(["--set", &format!("{key}={value}")]);
    }
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let bound = ghost
        .replace(r#""scope":"excluded""#, r#""scope":"required""#)
        .replace(r#",{"name":"subrosa:unbound","value":"true"}"#, "");
    assert!(text(&output.stdout).contains(&bound), "{}", text(&output.stdout));
}

/// Contract: a lock whose inputs equal the request replays. Otherwise, `sr why lock`
/// reports changed inputs and prospective moves without writing. `--locked` still rejects the lock. Later resolution
/// makes the same moves. Catches drafts writing or replacing locks, lost inputs, and draft moves differing from
/// resolved moves. Oracle: the fixture, read by hand.
#[test]
fn why_lock_drafts_each_change_and_writes_nothing() {
    let scratch = Scratch::new("draft", "beta = \"0.3\"\n");
    let run = |args: &[&str]| {
        let output = scratch.sr("registry", args);
        (output.status.code(), text(&output.stdout), text(&output.stderr))
    };
    assert_eq!(run(&["lock"]).0, Some(0));
    let (code, stdout, stderr) = run(&["why", "lock"]);
    assert_eq!(
        (code, stdout.as_str()),
        (Some(0), "subrosa.lock replays: its inputs equal the request\n"),
        "{stderr}"
    );
    let before = scratch.read("project/subrosa.lock");
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\nalpha = \"2\"\n",
    );
    let drafted = "subrosa.lock needs a change:\n  changed: `app`: { key = \"deps.alpha\", version = \"^2\" }\n\
                   subrosa.lock: added alpha 2 2.0.0\n";
    let (code, stdout, stderr) = run(&["why", "lock"]);
    assert_eq!((code, stdout.as_str()), (Some(0), drafted), "{stderr}");
    assert_eq!(scratch.read("project/subrosa.lock"), before);
    let (code, _, stderr) = run(&["lock", "--locked"]);
    assert_eq!((code, stderr.starts_with("error[SR6008]")), (Some(1), true), "{stderr}");
    let (code, stdout, stderr) = run(&["lock"]);
    assert_eq!(
        (code, stdout.as_str()),
        (Some(0), "subrosa.lock: added alpha 2 2.0.0\n"),
        "{stderr}"
    );
}

/// Contract: the next run loads the state that `sr why lock`, `sr why package`, and `sr vendor`
/// save, as it loads the state of `sr lock`. Catches a query of a command that `project::QUERIES` does not name: the
/// next run reads its record as corrupt, discards the state, and runs cold. Oracle: the `state` line of
/// `sr query --explain`.
#[test]
fn the_next_run_loads_the_state_of_each_command() {
    let scratch = Scratch::new("state", "beta = \"0.3\"\n");
    let loads = |args: &[&str]| {
        let output = scratch.sr("registry", args);
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        let view = text(&scratch.sr("registry", &["query", "--explain"]).stdout);
        let state = view.lines().find_map(|line| line.strip_prefix("state: "));
        assert!(
            state.is_some_and(|state| state.starts_with("loaded ")),
            "after `sr {}`:\n{view}",
            args.join(" ")
        );
    };
    loads(&["lock"]);
    loads(&["why", "lock"]);
    loads(&["why", "package", "beta"]);
    // A project with no registry package vendors offline.
    scratch.write("project/subrosa.toml", "[package]\nname = \"app\"\n");
    loads(&["vendor"]);
}

/// Contract: the `release` of a custom toolchain bounds the `rust-version` of each package that the lock of its domain takes.
/// `sr lock` needs no archive and no compiler for it. A lower `release` moves each package that needs a newer one.
/// Catches a lock that keeps a package which the compiler refuses: no byte of the lock names the release, so a store that
/// knows the lock by its bytes alone calls it current. Oracle: the fixture, read by hand.
#[test]
fn the_release_of_a_custom_toolchain_bounds_the_lock_of_its_domain() {
    let scratch = Scratch::new("custom-release", "");
    let newest = ALPHA_1_2.replace("\"yanked\":false", "\"yanked\":false,\"rust_version\":\"1.86\"");
    scratch.write(
        "registry/al/ph/alpha",
        &(scratch.read("registry/al/ph/alpha") + &newest),
    );
    scratch.write(
        "project/guest/subrosa.toml",
        "[package]\nname = \"guest\"\n\n[deps]\nalpha = \"1\"\n",
    );
    scratch.write("project/guest/src/main.rs", "fn main() {}\n");
    let locks = |release: &str, version: &str| {
        let root = format!(
            "[workspace]\nmembers = [\"guest\"]\n\n[toolchains.vendor]\nrelease = \"{release}\"\n\n[domains.guest]\n\
             members = [\"guest\"]\ntoolchain = \"vendor\"\n"
        );
        scratch.write("project/subrosa.toml", &root);
        let output = scratch.sr("registry", &["lock"]);
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        let lock = scratch.read("project/subrosa.guest.lock");
        assert!(lock.contains(&format!("version = \"{version}\"")), "{lock}");
    };
    locks("1.86", "1.2.0");
    locks("1.85", "1.1.0");
}

/// Contract: with no requirement, `sr add` writes the newest version that a resolve of the
/// domain takes with the requirement `*`, also past the version that the lock holds. The age policy holds back a newer
/// version, the bucket of another requirement keeps it from a duplicate, and the `msrv` solution bounds it where the
/// member states `rust-version`. The entry takes its place in the order of `[deps]`, and the lock takes its
/// requirement. Catches the newest version of the index, the locked version, a version above the `rust-version` of the
/// member, and an entry out of order. Oracle: the fixture, read by hand.
#[test]
fn sr_add_writes_the_newest_version_that_the_policy_admits() {
    let scratch = Scratch::new("add", "beta = \"0.3\"\n");
    // The lock takes `alpha 1.1.0`, which `sr add` relaxes.
    assert_eq!(scratch.sr("registry", &["lock"]).status.code(), Some(0));
    // `alpha 1.2.0` needs Rust 1.86. `alpha 1.3.0` is newer than `min-publish-age`.
    let alpha = scratch.read("registry/al/ph/alpha")
        + &ALPHA_1_2.replace("\"yanked\":false", "\"yanked\":false,\"rust_version\":\"1.86\"")
        + &(ALPHA_1_2.replace("1.2.0", "1.3.0"))
            .replace("a7\"", "a8\"")
            .replace("2026-01-04", "2099-01-04");
    scratch.write("registry/al/ph/alpha", &alpha);
    let add = |bound: &str| {
        let manifest = format!("[package]\nname = \"app\"\n{bound}\n[deps]\nbeta = \"0.3\"\n");
        scratch.write("project/subrosa.toml", &manifest);
        let output = scratch.sr("registry", &["add", "alpha"]);
        let lock = scratch.read("project/subrosa.lock");
        fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
        let written = scratch.read("project/subrosa.toml");
        (output.status.code(), text(&output.stdout), written, lock)
    };
    let (code, stdout, written, lock) = add("");
    assert_eq!(
        (code, stdout.as_str(), written.as_str()),
        (
            Some(0),
            "subrosa.toml: set deps.alpha = \"1.2.0\"\nsubrosa.lock: moved alpha 1 1.1.0 to 1.2.0 (newer `1.3.0` was published 0 \
             seconds ago, and the minimum age is 1 week)\n",
            "[package]\nname = \"app\"\n\n[deps]\nalpha = \"1.2.0\"\nbeta = \"0.3\"\n"
        )
    );
    assert!(
        lock.contains("{ key = \"deps.alpha\", version = \"^1.2.0\" }"),
        "{lock}"
    );
    let (code, stdout, written, _) = add("rust-version = \"1.85\"\n");
    assert_eq!(
        (code, stdout.lines().next(), written.as_str()),
        (
            Some(0),
            Some("subrosa.toml: set deps.alpha = \"1.1.0\""),
            "[package]\nname = \"app\"\nrust-version = \"1.85\"\n\n[deps]\nalpha = \"1.1.0\"\nbeta = \"0.3\"\n"
        )
    );
}

/// Contract: the versions that one `sr add` writes with no requirement come from one draft, so they solve together. Each
/// version of `beta` requires `alpha ^1`. So `alpha 2.0.0` adds a second bucket of `alpha`, and the draft takes the
/// bucket that the solution holds. `sr add alpha beta` writes `alpha 1.1.0`, and the lock holds one version of `alpha`.
/// Catches a draft of each new entry without the others, and a draft that keeps the newest bucket of `alpha`. Each one
/// writes `alpha 2.0.0`, and the lock holds two versions of `alpha` (SR6004). Oracle: the fixture, read by hand.
#[test]
fn sr_add_writes_versions_that_solve_together() {
    let scratch = Scratch::new("add-together", "");
    let output = scratch.sr("registry", &["add", "alpha", "beta"]);
    assert_eq!(
        (
            output.status.code(),
            text(&output.stdout),
            scratch.read("project/subrosa.toml")
        ),
        (
            Some(0),
            "subrosa.toml: set deps.alpha = \"1.1.0\"\nsubrosa.toml: set deps.beta = \"0.3.1\"\nsubrosa.lock: added \
             alpha 1 1.1.0\nsubrosa.lock: added beta 0.3 0.3.1\n"
                .to_owned(),
            "[package]\nname = \"app\"\n\n[deps]\nalpha = \"1.1.0\"\nbeta = \"0.3.1\"\n".to_owned()
        ),
        "{}",
        text(&output.stderr)
    );
}

/// Contract: `sr add` decides each new package first, with its bucket, in the order of the command, at its newest
/// version. A locked version moves where that version needs it. `delta 2.0.0` requires `gamma =1.0.0`. So `sr add delta
/// gamma` writes `delta 2.0.0`, and `sr add gamma delta` writes `gamma 1.1.0` and `delta 1.0.0`. With `gamma 1.1.0`
/// locked, `sr add delta` writes `delta 2.0.0` and moves `gamma`. Catches a choice of the bucket after the other
/// packages, which writes `delta 1.0.0` each time. Oracle: the fixture, read by hand.
#[test]
fn sr_add_decides_each_new_package_first_in_the_order_of_the_command() {
    let scratch = Scratch::new("add-first", "");
    let gamma = scratch.read("registry/ga/mm/gamma")
        + concat!(
            r#"{"name":"gamma","vers":"1.1.0","deps":[],"cksum":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab","#,
            r#""features":{},"yanked":false,"pubtime":"2026-01-05T00:00:00Z"}"#,
            "\n"
        );
    scratch.write("registry/ga/mm/gamma", &gamma);
    scratch.write(
        "registry/de/lt/delta",
        concat!(
            r#"{"name":"delta","vers":"1.0.0","deps":[],"cksum":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaac","#,
            r#""features":{},"yanked":false,"pubtime":"2026-01-05T00:00:00Z"}"#,
            "\n",
            r#"{"name":"delta","vers":"2.0.0","deps":[{"name":"gamma","req":"=1.0.0","features":[],"optional":false,"#,
            r#""default_features":true,"target":null,"kind":"normal"}],"cksum":"#,
            r#""aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaad","features":{},"yanked":false,"#,
            r#""pubtime":"2026-01-05T00:00:00Z"}"#,
            "\n"
        ),
    );
    let add = |deps: &str, args: &[&str]| {
        scratch.write(
            "project/subrosa.toml",
            &format!("[package]\nname = \"app\"\n\n[deps]\n{deps}"),
        );
        if !deps.is_empty() {
            assert_eq!(scratch.sr("registry", &["lock"]).status.code(), Some(0));
        }
        let output = scratch.sr("registry", &[&["add"], args].concat());
        fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
        (output.status.code(), text(&output.stdout))
    };
    assert_eq!(
        [
            add("", &["delta", "gamma"]),
            add("", &["gamma", "delta"]),
            add("gamma = \"1\"\n", &["delta"])
        ],
        [
            (
                Some(0),
                "subrosa.toml: set deps.delta = \"2.0.0\"\nsubrosa.toml: set deps.gamma = \"1.0.0\"\nsubrosa.lock: \
                 added delta 2 2.0.0\nsubrosa.lock: added gamma 1 1.0.0\n"
                    .to_owned()
            ),
            (
                Some(0),
                "subrosa.toml: set deps.gamma = \"1.1.0\"\nsubrosa.toml: set deps.delta = \"1.0.0\"\nsubrosa.lock: \
                 added delta 1 1.0.0\nsubrosa.lock: added gamma 1 1.1.0\n"
                    .to_owned()
            ),
            (
                Some(0),
                "subrosa.toml: set deps.delta = \"2.0.0\"\nsubrosa.lock: added delta 2 2.0.0\nsubrosa.lock: moved \
                 gamma 1 1.1.0 to 1.0.0\n"
                    .to_owned()
            )
        ]
    );
}

/// Contract (`sr add`): an edit writes only while each input that its plan read holds. Another writer changes
/// the root manifest while the plan of `sr add` waits for the index. The command fails with SR5032, which names the
/// root manifest, and writes no file: the member manifest keeps each byte, and no lock appears. Catches an edit that
/// checks only the base of the file that it replaces, so that a plan of the old root writes its entry. Oracle: the
/// origin edits the root at the first request for the index file of `alpha`. A plan of the new root writes `alpha =
/// true`, and a plan of the old root a version.
#[test]
fn sr_add_writes_nothing_when_an_input_of_its_plan_changes() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let scratch = Scratch::new("stale-add", "");
    scratch.write("project/subrosa.toml", "[workspace]\nmembers = [\"app\"]\n");
    let member = "[package]\nname = \"app\"\n";
    scratch.write("project/app/subrosa.toml", member);
    let (dir, root) = (scratch.0.join("registry"), scratch.0.join("project/subrosa.toml"));
    let edited = Arc::new(AtomicBool::new(false));
    let (url, _) = origin::origin(move |asked| {
        if asked.path == "/al/ph/alpha" && !edited.swap(true, Ordering::SeqCst) {
            let shared = "[workspace]\nmembers = [\"app\"]\n\n[workspace.deps]\nalpha = \"1\"\n";
            fs::write(&root, shared).unwrap();
        }
        match fs::read(dir.join(asked.path.trim_start_matches('/'))) {
            Ok(bytes) => (200, Vec::new(), bytes),
            Err(_) => (404, Vec::new(), Vec::new()),
        }
    });
    let output = scratch.sr(&url, &["add", "-p", "app", "alpha"]);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[SR5032]: `subrosa.toml` changed while subrosa used it\n"),
        "{stderr}"
    );
    assert_eq!(scratch.read("project/app/subrosa.toml"), member);
    assert!(!scratch.0.join("project/subrosa.lock").exists());
}

/// Contract: an entry takes the shortest form of the grammar. A member or a shared requirement
/// of the domain is `true`, or its features. `@` gives the requirement as written. An entry that exists takes the new
/// requirement and each new feature in place, and keeps each other key and its comment. An optional entry takes a
/// feature that enables it. A requirement that does not resolve leaves each file as it was. Catches a rewrite of the
/// manifest, a requirement on a name of the workspace, lost features, an optional entry that does not load, and a write
/// that a failed lock keeps. Oracle: the manifests, written by hand.
#[test]
fn sr_add_writes_the_shortest_entry_and_keeps_each_other_byte() {
    let scratch = Scratch::new("forms", "");
    let beta = scratch.read("registry/be/ta/beta");
    scratch.write(
        "registry/be/ta/beta",
        &beta.replace("\"features\":{}", "\"features\":{\"x\":[],\"y\":[]}"),
    );
    scratch.write(
        "project/subrosa.toml",
        "[workspace]\nmembers = [\"app\", \"util\"]\n\n[workspace.deps]\ngamma = \"1\"\n",
    );
    scratch.write(
        "project/app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\n# The parser.\nbeta = { version = \"0.3\", features = [\"x\"] } # kept\n",
    );
    scratch.write(
        "project/util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[features]\nfast = []\n",
    );
    let add = |args: &[&str]| {
        let output = scratch.sr("registry", &[&["add", "-p", "app"], args].concat());
        (output.status.code(), text(&output.stdout), text(&output.stderr))
    };
    for args in [
        &["util", "-F", "fast"][..],
        &["gamma"],
        &["beta@0.3.1", "-F", "y,x", "--optional"],
    ] {
        let (code, _, stderr) = add(args);
        assert_eq!(code, Some(0), "{args:?}: {stderr}");
    }
    let manifest = "[package]\nname = \"app\"\n\n[deps]\n# The parser.\nbeta = { version = \"0.3.1\", features = [\"x\", \
                    \"y\"], optional = true } # kept\ngamma = true\nutil = [\"fast\"]\n\n[features]\nbeta = [\"dep:beta\"]\n";
    assert_eq!(scratch.read("project/app/subrosa.toml"), manifest);
    let lock = scratch.read("project/subrosa.lock");
    let (code, _, stderr) = add(&["alpha@9"]);
    assert_eq!((code, stderr.starts_with("error[SR6010]")), (Some(1), true), "{stderr}");
    assert_eq!(
        (
            scratch.read("project/app/subrosa.toml"),
            scratch.read("project/subrosa.lock")
        ),
        (manifest.to_owned(), lock)
    );
}

/// Contract: `sr remove` removes the entry with its comment lines, and each feature entry
/// that names it, then locks. A feature entry stays while `[deps]` or `[build-deps]` still holds the name. A table
/// that the removal leaves empty goes with its header, as with `cargo remove` and `sr fix`. JSON mode writes an `edit`
/// record for each key, with `null` for a removed key. A name with no entry is SR1006, and writes nothing. Catches a
/// feature entry that no longer loads, a feature entry of a dependency that stays, a lock that keeps the package, a
/// removed key with a value, and an empty `[build-deps]` that stays. Oracle: the manifests and the record, by hand.
#[test]
fn sr_remove_removes_the_entry_and_each_feature_entry_that_names_it() {
    let scratch = Scratch::new("remove", "");
    for (file, features) in [("al/ph/alpha", "{\"z\":[]}"), ("be/ta/beta", "{\"x\":[]}")] {
        let path = format!("registry/{file}");
        scratch.write(
            &path,
            &scratch
                .read(&path)
                .replace("\"features\":{}", &format!("\"features\":{features}")),
        );
    }
    let features = "[features]\nfast = [\"dep:beta\", \"beta/x\", \"dep:beta/x\", \"alpha/z\"]\n";
    scratch.write(
        "project/subrosa.toml",
        &format!(
            "[package]\nname = \"app\"\n\n[deps]\nalpha = \"1\"\n# The parser.\nbeta = {{ version = \"0.3\", optional = \
             true }}\n\n[build-deps]\nalpha = \"1\"\n\n{features}"
        ),
    );
    let remove = |args: &[&str]| {
        let output = scratch.sr("registry", &[&["remove"], args].concat());
        (output.status.code(), text(&output.stdout), text(&output.stderr))
    };
    let (code, stdout, stderr) = remove(&["--build", "alpha", "--format", "json"]);
    let edits: Vec<&str> = (stdout.lines())
        .filter(|line| line.starts_with("{\"type\":\"edit\""))
        .collect();
    let edit = r#"{"type":"edit","file":"subrosa.toml","key":"build-deps.alpha","value":null}"#;
    assert_eq!((code, edits), (Some(0), vec![edit]), "{stderr}");
    let (code, stdout, stderr) = remove(&["beta"]);
    assert_eq!(
        (code, stdout.as_str()),
        (
            Some(0),
            "subrosa.toml: removed deps.beta\nsubrosa.toml: set features.fast = [\"alpha/z\"]\nsubrosa.lock: removed beta 0.3 0.3.1\n"
        ),
        "{stderr}"
    );
    let manifest = "[package]\nname = \"app\"\n\n[deps]\nalpha = \"1\"\n\n[features]\nfast = [\"alpha/z\"]\n";
    assert_eq!(scratch.read("project/subrosa.toml"), manifest);
    let (code, _, stderr) = remove(&["gamma"]);
    let absent = "error[SR1006]: `subrosa.toml` has no `gamma` in `[deps]`\n";
    assert_eq!((code, stderr.starts_with(absent)), (Some(1), true), "{stderr}");
    assert_eq!(scratch.read("project/subrosa.toml"), manifest);
}

/// Contract: `--when` names one entry of a dependency by its condition. With no `--when`, the commands take the entry
/// that applies on each target, as `cargo add` and `cargo remove` take `[dependencies]` with no `--target`. `sr add`
/// edits that entry in place, adds an element to a platform array for a new condition, and makes a platform array of
/// one entry of another condition. `sr remove` removes one element with its comment lines, and the last entry takes the
/// dependency. A condition with no entry is SR1006, which names the entries, and writes nothing. Catches the `sr add`
/// that replaced a platform array with one requirement and dropped each other entry and its features (2026-12-04).
/// Oracle: the manifests, written by hand.
#[test]
fn the_entries_of_a_platform_array_take_one_edit_each() {
    let scratch = Scratch::new(
        "platforms",
        "alpha = [\n  { version = \"1\" },\n  # Unix only.\n  { version = \"1\", features = [\"z\"], when = \"cfg(unix)\" \
         },\n]\nbeta = \"0.3\"\n",
    );
    for (file, features) in [("al/ph/alpha", "{\"z\":[]}"), ("be/ta/beta", "{\"x\":[]}")] {
        let path = format!("registry/{file}");
        let text = scratch
            .read(&path)
            .replace("\"features\":{}", &format!("\"features\":{features}"));
        scratch.write(&path, &text);
    }
    let run = |args: &[&str]| {
        let output = scratch.sr("registry", args);
        (output.status.code(), text(&output.stderr))
    };
    for args in [
        &["add", "alpha@1.1"][..],
        &["add", "alpha@2", "--when", "cfg(windows)"],
        &["add", "beta@0.3", "-F", "x", "--when", "cfg(unix)"],
    ] {
        let (code, stderr) = run(args);
        assert_eq!(code, Some(0), "{args:?}: {stderr}");
    }
    let beta = "beta = [{ version = \"0.3\" }, { version = \"0.3\", features = [\"x\"], when = \"cfg(unix)\" }]\n";
    let added = format!(
        "[package]\nname = \"app\"\n\n[deps]\nalpha = [\n  {{ version = \"1.1\" }},\n  # Unix only.\n  {{ version = \"1\", \
         features = [\"z\"], when = \"cfg(unix)\" }},\n  {{ version = \"2\", when = \"cfg(windows)\" }},\n]\n{beta}"
    );
    assert_eq!(scratch.read("project/subrosa.toml"), added);
    let (code, stderr) = run(&["remove", "alpha", "--when", "cfg(unix)"]);
    assert_eq!(code, Some(0), "{stderr}");
    let windows = "  { version = \"2\", when = \"cfg(windows)\" },\n]\n";
    let removed =
        format!("[package]\nname = \"app\"\n\n[deps]\nalpha = [\n  {{ version = \"1.1\" }},\n{windows}{beta}");
    assert_eq!(scratch.read("project/subrosa.toml"), removed);
    let (code, stderr) = run(&["remove", "alpha", "--when", "cfg(linux)"]);
    let absent = "error[SR1006]: `subrosa.toml` has no `alpha` in `[deps]` with `--when 'cfg(linux)'`\n  = help: name \
                  an entry of `alpha`: no `--when`, `--when 'cfg(windows)'`\n";
    assert_eq!((code, stderr.starts_with(absent)), (Some(1), true), "{stderr}");
    assert_eq!(scratch.read("project/subrosa.toml"), removed);
    let (code, stderr) = run(&["remove", "alpha"]);
    assert_eq!(code, Some(0), "{stderr}");
    let one = format!("[package]\nname = \"app\"\n\n[deps]\nalpha = [\n{windows}{beta}");
    assert_eq!(scratch.read("project/subrosa.toml"), one);
    let (code, stderr) = run(&["remove", "alpha", "--when", "cfg(windows)"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(
        scratch.read("project/subrosa.toml"),
        format!("[package]\nname = \"app\"\n\n[deps]\n{beta}")
    );
}

/// Contract: `sr new` makes a package with the name of its directory and the edition 2024
/// explicit, and a binary or with `--lib` a library. Below a workspace it joins `members`, unless a pattern of
/// `members` matches it, and the command locks. Outside each project it is a lone package, also below a directory that
/// does not exist or that a `!` entry of `members` holds. Below a lone package, that manifest takes
/// `[workspace]`, and keeps its own keys. A directory that exists is SR1022. A name that does not load leaves no file.
/// Catches a member that the workspace does not list, a pattern that takes a second entry, a check of a lone package in
/// the wrong directory, a lone package that does not become a root, a member below a `!` entry, and a failed package
/// that stays. Oracle: the files, written by hand.
#[test]
fn sr_new_makes_a_package_and_joins_the_workspace_above_it() {
    let scratch = Scratch::new("new", "");
    let root = "[workspace]\nmembers = [\"crates/*\", \"!crates/fixture\"]\n";
    scratch.write("project/subrosa.toml", root);
    let new = |args: &[&str]| {
        let output = scratch.sr("registry", &[&["new"], args].concat());
        (output.status.code(), text(&output.stdout), text(&output.stderr))
    };
    let (code, stdout, stderr) = new(&["crates/one"]);
    assert_eq!(
        (code, stdout.as_str()),
        (Some(0), "created the package `one`\n"),
        "{stderr}"
    );
    assert_eq!(
        (
            scratch.read("project/crates/one/subrosa.toml"),
            scratch.read("project/crates/one/src/main.rs"),
            scratch.read("project/subrosa.toml")
        ),
        (
            "[package]\nname = \"one\"\nedition = \"2024\"\n".to_owned(),
            "fn main() {\n    println!(\"Hello, world!\");\n}\n".to_owned(),
            root.to_owned()
        )
    );
    assert!(
        scratch
            .read("project/subrosa.lock")
            .contains("\n[member.one]\ndir = \"crates/one\"\n")
    );
    let (code, stdout, _) = new(&["tools/two", "--lib"]);
    assert_eq!(
        (code, stdout.as_str(), scratch.read("project/tools/two/src/lib.rs")),
        (
            Some(0),
            "created the package `two`\nsubrosa.toml: set workspace.members = [\"crates/*\", \"!crates/fixture\", \
             \"tools/two\"]\n",
            String::new()
        )
    );
    let (code, _, stderr) = new(&["crates/one"]);
    assert_eq!(
        (code, stderr.starts_with("error[SR1022]: `crates/one` exists\n")),
        (Some(1), true),
        "{stderr}"
    );
    let (code, _, stderr) = new(&["crates/bad", "--name", "1x"]);
    assert_eq!(
        (
            code,
            stderr.starts_with("error[SR1005]"),
            scratch.0.join("project/crates/bad").exists()
        ),
        (Some(1), true, false),
        "{stderr}"
    );
    let listed = scratch.read("project/subrosa.toml");
    let (code, stdout, stderr) = new(&["crates/fixture/three"]);
    assert_eq!(
        (code, stdout.as_str(), scratch.read("project/subrosa.toml")),
        (Some(0), "created the package `three`\n", listed),
        "{stderr}"
    );
    assert_eq!(new(&["../lone/app"]).0, Some(0));
    assert_eq!(new(&["../lone/app/inner"]).0, Some(0));
    assert_eq!(
        scratch.read("lone/app/subrosa.toml"),
        "[package]\nname = \"app\"\nedition = \"2024\"\n\n[workspace]\nmembers = [\"inner\"]\n"
    );
}

/// Initializing a directory preserves the user's sources and directs Cargo projects to import.
/// A package with only an existing library must not get a binary run hint.
/// A failed initialization must keep unrelated files and undo only the files that it created.
/// The fixture supplies an existing library and an unrelated readme. Initialization must keep both and create
/// no binary source.
#[test]
fn init_preserves_existing_files_and_explains_cargo_migration() {
    let scratch = Scratch::new("init-package", "");
    fs::remove_file(scratch.0.join("project/subrosa.toml")).unwrap();
    scratch.write("project/README.md", "Keep this file.\n");
    scratch.write("project/src/lib.rs", "pub const ANSWER: u8 = 42;\n");
    let init = |args: &[&str]| scratch.sr("registry", &[&["init"][..], args].concat());
    let first = init(&[]);
    assert_eq!(
        first.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(first.stdout, b"Initialized package `project`.\n");
    assert_eq!(first.stderr, b"");
    assert_eq!(
        scratch.read("project/subrosa.toml"),
        "[package]\nname = \"project\"\nedition = \"2024\"\n"
    );
    assert_eq!(scratch.read("project/src/lib.rs"), "pub const ANSWER: u8 = 42;\n");
    assert!(!scratch.0.join("project/src/main.rs").exists());
    assert_eq!(init(&[]).status.code(), Some(1));
    scratch.write(
        "cargo/Cargo.toml",
        "[package]\nname = 'already-here'\nversion = '0.1.0'\n",
    );
    let cargo = init(&["../cargo"]);
    assert_eq!(cargo.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&cargo.stderr).contains("run `sr import --check`"));
    assert!(!scratch.0.join("cargo/subrosa.toml").exists());
    scratch.write("other/README.md", "My notes.\n");
    let invalid = init(&["../other", "--name", "1x"]);
    assert_eq!(invalid.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("SR1005"));
    assert_eq!(scratch.read("other/README.md"), "My notes.\n");
    assert!(!scratch.0.join("other/src").exists());
    assert!(!scratch.0.join("other/subrosa.toml").exists());
    assert_eq!(scratch.read("project/README.md"), "Keep this file.\n");
}

/// A new template gets a next command only in the current directory. JSON names each file that this invocation created.
/// Catches a hint for the wrong package, a success footer, and a preserved source reported as new.
#[test]
fn init_reports_the_files_it_creates_and_the_command_that_works_here() {
    let scratch = Scratch::new("init-output", "");
    scratch.write("kept/hello/src/lib.rs", "pub const X: u8 = 1;\n");
    scratch.write("project/src/main.rs", "fn main() {}\n");
    for (dir, args, expected) in [
        (
            "project/tools/leaf",
            &[][..],
            "Initialized package `leaf`. Try `sr run -p leaf`.\nsubrosa.toml: set workspace.members = [\"tools/leaf\"]\n",
        ),
        ("bin/hello", &[][..], "Initialized package `hello`. Try `sr run`.\n"),
        (
            "lib/hello",
            &["--lib"],
            "Initialized package `hello`. Try `sr check`.\n",
        ),
        (
            "outside",
            &["tools/leaf"],
            "Initialized package `leaf` in `tools/leaf`.\n",
        ),
        (
            "json/hello",
            &["--format", "json"],
            "{\"type\":\"new\",\"name\":\"hello\",\"created\":[\"src/main.rs\",\"subrosa.toml\"]}\n",
        ),
        (
            "kept/hello",
            &["--format", "json"],
            "{\"type\":\"new\",\"name\":\"hello\",\"created\":[\"subrosa.toml\"]}\n",
        ),
        (
            "outside",
            &["../tools/data", "--lib", "--format", "json"],
            "{\"type\":\"new\",\"name\":\"data\",\"created\":[\"../tools/data/src/lib.rs\",\"../tools/data/subrosa.toml\"]}\n",
        ),
    ] {
        let cwd = scratch.0.join(dir);
        fs::create_dir_all(&cwd).unwrap();
        let output = scratch
            .command("registry", &[&["init"][..], args].concat())
            .current_dir(cwd)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        assert_eq!(output.stdout, expected.as_bytes(), "{dir}");
        assert_eq!(output.stderr, b"", "{dir}");
    }
}

/// Contract: each locked package record lists shortest member paths, requirements,
/// and version reasons. A path that only a test needs is there when no other one exists. Reports conflicts preventing
/// newer versions and fixes permitting them, or that `sr update` takes them. Also names newer releases outside all
/// requirements. JSON writes one `why` record. A name that no lock holds is SR6012. A lock that holds only the records of
/// the name answers for each. Catches non-shortest paths, a path of the tests that hides the path of the program, lost
/// requirements, and incorrect newer-version feasibility. Catches omitted records and packages treated as absent when
/// alone in the lock. Oracle: the fixture (`alpha` 1.0.0, 1.1.0, and 2.0.0, and `beta 0.3.1` on `alpha ^1`), read by
/// hand.
#[test]
fn why_a_package_has_its_place_and_its_version() {
    let scratch = Scratch::new("why", "beta = \"0.3\"\nalpha = \"=1.0.0\"\n");
    let why = |args: &[&str]| {
        let output = scratch.sr("registry", &[&["why", "package"], args].concat());
        (output.status.code(), text(&output.stdout), text(&output.stderr))
    };
    let exact = "alpha 1: 1.0.0 in subrosa.lock\n  path: app → alpha 1.0.0\n\
                 \x20 required: `subrosa.toml` requires `alpha =1.0.0` at `deps.alpha`\n\
                 \x20 required: `beta 0.3.1` requires `alpha ^1`\n  reason: newer `1.1.0` does not solve:\n\
                 \x20 reason: Because no version of `alpha` matches `=1.0.0` (`1.0.0` is not the pinned `1.1.0`), the \
                 requirements have no solution.\n\
                 \x20 reason: to take it, require `alpha =1.1.0` at `deps.alpha` in `subrosa.toml`\n\
                 \x20 reason: the newest release is `2.0.0`, and no requirement on `alpha` takes it\n";
    let (code, stdout, stderr) = why(&["alpha"]);
    assert_eq!((code, stdout.as_str()), (Some(0), exact), "{stderr}");
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\n\n[test-deps]\nalpha = \"1\"\n",
    );
    let kept = "alpha 1: 1.0.0 in subrosa.lock\n  path: app → beta 0.3.1 → alpha 1.0.0\n\
                \x20 required: `subrosa.toml` requires `alpha ^1` at `test-deps.alpha`\n\
                \x20 required: `beta 0.3.1` requires `alpha ^1`\n\
                \x20 reason: the lock keeps `1.0.0`, and `sr update alpha` takes `1.1.0`\n\
                \x20 reason: the newest release is `2.0.0`, and no requirement on `alpha` takes it\n";
    let (code, stdout, stderr) = why(&["alpha"]);
    assert_eq!((code, stdout.as_str()), (Some(0), kept), "{stderr}");
    let (_, json, _) = why(&["beta", "--format", "json"]);
    let record = "{\"type\":\"why\",\"file\":\"subrosa.lock\",\"identity\":\"beta 0.3\",\"version\":\"0.3.1\",\
                  \"paths\":[[\"app\",\"beta 0.3.1\"]],\"required\":[\"`subrosa.toml` requires `beta ^0.3` at `deps.beta`\"],\
                  \"reasons\":[\"`0.3.1` is the newest version of `beta 0.3.x` that the filters keep\"]}\n";
    assert_eq!(json, record);
    let (code, _, stderr) = why(&["gamma"]);
    assert_eq!(
        (
            code,
            stderr.starts_with("error[SR6012]: no lock holds a record of `gamma`\n")
        ),
        (Some(1), true),
        "{stderr}"
    );
    // A lock that holds only the records of the name answers for them.
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nalpha = \"=1.0.0\"\n",
    );
    let alone = "alpha 1: 1.0.0 in subrosa.lock\n  path: app → alpha 1.0.0\n\
                 \x20 required: `subrosa.toml` requires `alpha =1.0.0` at `deps.alpha`\n  reason: newer `1.1.0` does not solve:\n\
                 \x20 reason: Because no version of `alpha` matches `=1.0.0` (`1.0.0` is not the pinned `1.1.0`), the \
                 requirements have no solution.\n\
                 \x20 reason: to take it, require `alpha =1.1.0` at `deps.alpha` in `subrosa.toml`\n\
                 \x20 reason: the newest release is `2.0.0`, and no requirement on `alpha` takes it\n";
    let (code, stdout, stderr) = why(&["alpha"]);
    assert_eq!((code, stdout.as_str()), (Some(0), alone), "{stderr}");
}

/// Contract: added or moved records name the newest same-bucket version withheld by age policy and its
/// reason. Includes JSON output. A record with no such version has no note. Read guesses follow the newest matching
/// release, including age-withheld releases. Guesses never read by a solve count as waste. Catches lost
/// notes, notes despite eligible newer versions, missing JSON notes, notes naming other buckets, and reads without
/// guesses. Oracle: fixture `alpha 1.2.0` and `2.1.0` publish yesterday at 00:00 UTC. Their one-to-two-day age fails
/// the default seven-day policy, checked by hand.
#[test]
fn a_resolve_names_what_the_age_held_back() {
    let scratch = Scratch::new("held", "beta = \"0.3\"\n");
    let today = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        / 86_400;
    let yesterday = subrosa::format::toml::Date::from_unix_days(i64::try_from(today).unwrap() - 1);
    // `alpha 1.2.0` names `gamma`, which no kept version of `alpha` names.
    let edge = r#""deps":[{"name":"gamma","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}]"#;
    let young = ALPHA_1_2.replace("\"deps\":[]", edge).replace(
        "2026-01-04T00:00:00Z",
        &format!(
            "{:04}-{:02}-{:02}T00:00:00Z",
            yesterday.year, yesterday.month, yesterday.day
        ),
    );
    let alpha = scratch.read("registry/al/ph/alpha");
    // `alpha 2.1.0` is young too, but it is no version of bucket 1, so the note names `1.2.0`.
    let other = young.replace("1.2.0", "2.1.0").replace("a7\"", "a9\"");
    scratch.write("registry/al/ph/alpha", &format!("{alpha}{young}{other}"));
    let added = scratch.sr("registry", &["lock"]);
    assert_eq!(
        text(&added.stdout),
        "subrosa.lock: added alpha 1 1.1.0 (newer `1.2.0` was published 1 day ago, and the minimum age is 1 week)\n\
         subrosa.lock: added beta 0.3 0.3.1\n",
        "{}",
        text(&added.stderr)
    );
    fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
    let json = scratch.sr("registry", &["lock", "--format", "json"]);
    let held = "{\"type\":\"move\",\"file\":\"subrosa.lock\",\"identity\":\"alpha 1\",\"from\":null,\"to\":\"1.1.0\",\
                \"held\":\"newer `1.2.0` was published 1 day ago, and the minimum age is 1 week\",\"cause\":[]}\n";
    assert!(text(&json.stdout).contains(held), "{}", text(&json.stdout));
    // The `alpha` guess follows newest matching `^1` release `1.2.0`, reading `gamma`. No solve reads
    // `gamma`, so one guess is waste.
    assert!(text(&json.stdout).contains("\"wasted\":1}"), "{}", text(&json.stdout));
}

/// An imported Cargo ban must leave the locked version in place until the team requires enforcement.
#[test]
fn an_imported_ban_does_not_change_the_lock_before_opt_in() {
    for extra in ["unknown=true\n", ""] {
        let scratch = Scratch::new("imported-ban", "");
        fs::remove_file(scratch.0.join("project/subrosa.toml")).unwrap();
        scratch.write("project/src/lib.rs", "");
        scratch.write(
            "project/Cargo.toml",
            "[package]\nname='app'\nversion='1.0.0'\nedition='2021'\n[dependencies]\nalpha='=1.0.0'\n",
        );
        scratch.write(
            "project/Cargo.lock",
            &format!(
                "version=4\n[[package]]\nname='app'\nversion='1.0.0'\ndependencies=['alpha']\n\
             [[package]]\nname='alpha'\nversion='1.0.0'\nsource='registry+https://github.com/rust-lang/crates.io-index'\nchecksum='{}'\n",
                checksum('1')
            ),
        );
        scratch.write(
            "project/deny.toml",
            &format!("[bans]\ndeny=[{{crate='alpha',reason='team decision'}}]\n{extra}"),
        );
        let imported = scratch.sr("registry", &["import"]);
        assert_eq!(imported.status.code(), Some(0), "{}", text(&imported.stderr));
        assert_eq!(text(&imported.stderr).contains("SR3003"), !extra.is_empty());
        let locked = scratch.sr("registry", &["lock", "--locked"]);
        assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
        assert!(
            scratch
                .read("project/subrosa.lock")
                .contains("[package.\"alpha 1\"]\nversion = \"1.0.0\"")
        );
        let policy = scratch
            .read("project/subrosa.toml")
            .replace("[policy]\n", "[policy]\nrequired=['check','test','supply-chain']\n");
        scratch.write("project/subrosa.toml", &policy);
        let conflict = scratch.sr("registry", &["lock"]);
        assert_eq!(conflict.status.code(), Some(1));
        assert!(
            text(&conflict.stderr).contains("is denied by the project supply-chain policy (team decision)"),
            "{}",
            text(&conflict.stderr)
        );
    }
}

/// A denied version falls out of a fresh solve. A conflict identifies the ban when no alternative remains.
#[test]
fn the_solver_proves_the_supply_ban_and_chooses_an_allowed_version() {
    let scratch = Scratch::new("supply-ban", "beta = \"0.3\"\n");
    let manifest = scratch.read("project/subrosa.toml");
    let check = |version: &str| {
        scratch.write("project/subrosa.toml", &format!(
            "{manifest}\n[policy.supply-chain]\ndeny=[{{package='beta',version='{version}',reason='team decision'}}]\n",
        ));
        scratch.sr("registry", &["lock"])
    };
    let alternate = check("=0.3.1");
    assert_eq!(alternate.status.code(), Some(0), "{}", text(&alternate.stderr));
    assert!(
        scratch
            .read("project/subrosa.lock")
            .contains("[package.\"beta 0.3\"]\nversion = \"0.3.0\"")
    );
    let conflict = check("0.3");
    assert_eq!(conflict.status.code(), Some(1));
    assert!(
        text(&conflict.stderr).contains("is denied by the project supply-chain policy (team decision)"),
        "{}",
        text(&conflict.stderr)
    );
}

/// A transitive feature or wrapper ban selects an allowed release. An exact root pin gives a checked conflict.
#[test]
fn the_solver_respects_the_features_and_dependents_of_a_linked_release() {
    let scratch = Scratch::new("supply-edges", "beta='0.3'\n");
    let beta = scratch.read("registry/be/ta/beta");
    let (older, newer) = beta.split_once('\n').unwrap();
    scratch.write(
        "registry/be/ta/beta",
        &format!(
            "{older}\n{}",
            newer.replace("\"features\":[]", "\"features\":[\"native\"]")
        ),
    );
    let alpha = scratch
        .read("registry/al/ph/alpha")
        .replace("\"features\":{}", "\"features\":{\"native\":[]}");
    scratch.write("registry/al/ph/alpha", &alpha);
    let resolve = |req: &str, policy: &str| {
        scratch.write(
            "project/subrosa.toml",
            &format!("[package]\nname='app'\n[deps]\nbeta='{req}'\n[policy.supply-chain]\n{policy}\n"),
        );
        scratch.sr("registry", &["lock"])
    };
    let wrappers = "deny=[{package='alpha',version='=1.1.0',via=['approved'],reason='reviewed dependent'}]";
    let output = resolve("0.3", wrappers);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert!(
        scratch
            .read("project/subrosa.lock")
            .contains("[package.\"alpha 1\"]\nversion = \"1.0.0\"")
    );
    let output = resolve(
        "0.3",
        "deny=[{package='alpha',via=['approved'],reason='reviewed dependent'}]",
    );
    assert_eq!(output.status.code(), Some(1));
    let proof = text(&output.stderr);
    assert!(
        proof.contains("only through `approved` (reviewed dependent)"),
        "{proof}"
    );
    let features = "features=[{package='alpha',deny=['native']}]";
    let output = resolve("0.3", features);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert!(
        scratch
            .read("project/subrosa.lock")
            .contains("[package.\"beta 0.3\"]\nversion = \"0.3.0\"")
    );
    let output = resolve("=0.3.1", features);
    assert_eq!(output.status.code(), Some(1));
    let proof = text(&output.stderr);
    assert!(
        proof.contains("the project supply-chain policy forbids") && proof.contains("native"),
        "{proof}"
    );
}

/// Contract: the supply rules judge the packages that a build can have, as cargo-deny does. A lock holds more: Cargo also
/// locks a dependency below `cfg(any())`, and one that only a weak feature names. Catches a passing Cargo policy that
/// stops `sr lock` or `sr export`, a rule that no longer moves a judged package, and a lock that moves it back.
/// Oracle: the verdict of cargo-deny 0.22.3 for each graph, and the versions of the fixture by hand.
#[test]
fn the_supply_rules_judge_only_what_a_build_can_have() {
    let scratch = Scratch::new("supply-judged", "");
    let alpha = scratch.read("registry/al/ph/alpha");
    let alpha = alpha.replace("\"features\":{}", "\"features\":{\"native\":[]}");
    scratch.write("registry/al/ph/alpha", &alpha);
    let beta = scratch.read("registry/be/ta/beta");
    let beta = beta.replace("\"features\":[]", "\"features\":[\"native\"]");
    let lock = |when: &str, deps: &str, policy: &str| {
        let target = format!("\"target\":\"{when}\"");
        scratch.write("registry/be/ta/beta", &beta.replace("\"target\":null", &target));
        let manifest = format!(
            "[toolchain]\nchannel='{}'\n[package]\nname='app'\n[deps]\n{deps}\n[policy.supply-chain]\n{policy}\n",
            pinned::channel()
        );
        scratch.write("project/subrosa.toml", &manifest);
        let held = scratch.0.join("project/subrosa.lock");
        if held.exists() {
            fs::remove_file(held).unwrap();
        }
        let output = scratch.sr("registry", &["lock"]);
        (output.status.code(), text(&output.stderr))
    };
    let linux = "targets=['x86_64-unknown-linux-gnu']";
    let both = "targets=['x86_64-unknown-linux-gnu','x86_64-pc-windows-msvc']";
    for rule in [
        "deny=[{package='alpha',reason='team decision'}]",
        "features=[{package='alpha',deny=['native']}]",
    ] {
        for (when, targets, passes) in [
            ("cfg(any())", "", true),
            ("cfg(windows)", "", false),
            ("cfg(windows)", linux, true),
            ("cfg(windows)", both, false),
        ] {
            let (code, stderr) = lock(when, "beta='0.3'", &format!("{targets}\n{rule}"));
            assert_eq!(code, Some(i32::from(!passes)), "{when} {targets} {rule}: {stderr}");
            assert_eq!(stderr.contains("the project supply-chain policy"), !passes, "{stderr}");
            if passes {
                let held = scratch.read("project/subrosa.lock");
                assert!(held.contains("[package.\"alpha 1\"]\nversion = \"1.1.0\""), "{held}");
            }
        }
    }
    // `app` has `alpha`, so the rule moves it. The edge of `beta` that no build has takes that version too.
    let deny = "deny=[{package='alpha',version='=1.1.0',reason='team decision'}]";
    let (code, stderr) = lock("cfg(any())", "alpha='1'\nbeta='0.3'", deny);
    assert_eq!(code, Some(0), "{stderr}");
    let held = scratch.read("project/subrosa.lock");
    assert!(held.contains("[package.\"alpha 1\"]\nversion = \"1.0.0\""), "{held}");
    // `gamma` names `alpha` only as `alpha?/native`, so `Cargo.lock` alone holds it.
    let gamma = scratch.read("registry/ga/mm/gamma");
    let edge = r#"{"name":"alpha","req":"^1","features":[],"optional":true,"default_features":true}"#;
    let gamma = (gamma.replace("\"deps\":[]", &format!("\"deps\":[{edge}]")))
        .replace("\"features\":{}", "\"features\":{\"default\":[\"alpha?/native\"]}");
    scratch.write("registry/ga/mm/gamma", &gamma);
    scratch.write("project/src/lib.rs", "");
    let (code, stderr) = lock(
        "cfg(any())",
        "gamma='1'",
        "deny=[{package='alpha',reason='team decision'}]",
    );
    assert_eq!(code, Some(0), "{stderr}");
    assert!(!scratch.read("project/subrosa.lock").contains("alpha"));
    let exported = scratch.sr("registry", &["export"]);
    assert_eq!(exported.status.code(), Some(0), "{}", text(&exported.stderr));
    assert!(scratch.read("project/Cargo.lock").contains("name = \"alpha\""));
}

/// Contract: unsatisfiable resolution gives SR6010 and writes no lock. Labels the manifest requirement
/// key, reports proof steps as notes, and gives solve-proved fixes as help. Catches a report with no label, no proof,
/// or no fix, and a conflict that writes a lock. Oracle: the fixture, whose `beta` has 0.3.0 and 0.3.1, and the
/// grammar of the explanations, read by hand.
#[test]
fn a_conflict_reports_its_proof_at_its_key() {
    let scratch = Scratch::new("conflict", "beta = \"=0.3.9\"\n");
    let failed = scratch.sr("registry", &["lock"]);
    let report = "error[SR6010]: the requirements of `subrosa.lock` have no solution\n --> subrosa.toml:5:8\n  |\n\
                  5 | beta = \"=0.3.9\"\n  |        ^^^^^^^^ required here\n  |\n\
                  \x20 = note: Because no version of `beta` matches `=0.3.9` (the newest near it is `0.3.1`), the \
                  requirements have no solution.\n\
                  \x20 = help: require `beta =0.3.1` at `deps.beta` in `subrosa.toml`\n\
                  Run `sr explain SR6010` for the explanation.\n";
    assert_eq!(
        (failed.status.code(), text(&failed.stderr)),
        (Some(1), report.to_owned())
    );
    assert!(!scratch.0.join("project/subrosa.lock").exists());
}

/// A transitive patch belongs to the domain and registry of its incoming edge.
/// A package with the same name in another domain keeps its registry lock through edits and locked replay.
#[test]
fn a_domain_patch_tracks_only_the_edges_that_select_it() {
    let scratch = Scratch::new("patch-edges", "");
    let manifest = |scope: &str| {
        scratch.write(
            "project/subrosa.toml",
            &format!(
                "[workspace]\nmembers = ['app', 'tools']\n[domains.tools]\nmembers = ['tools']\n\
             [patch]\nlocal = {{ package = 'alpha', path = '../vendor', {scope} }}\n"
            ),
        );
    };
    let vendor = |version: &str| {
        scratch.write(
            "vendor/Cargo.toml",
            &format!("[package]\nname='alpha'\nversion='{version}'\n"),
        )
    };
    vendor("1.9.0");
    scratch.write("vendor/src/lib.rs", "");
    scratch.write(
        "project/app/subrosa.toml",
        "[package]\nname='app'\n[deps]\nrenamed={package='beta',version='0.3'}\n",
    );
    scratch.write(
        "project/tools/subrosa.toml",
        "[package]\nname='tools'\n[deps]\nalpha='1'\n",
    );
    manifest("from='crates-io', domain='default'");
    let run = |args: &[&str]| {
        let result = scratch.sr("registry", args);
        assert_eq!(result.status.code(), Some(0), "{}", text(&result.stderr));
        text(&result.stdout)
    };
    run(&["lock"]);
    let other = "project/subrosa.tools.lock";
    let held = scratch.read(other);
    assert!(
        held.contains("[package.\"alpha 1\"]\nversion = \"1.1.0\"") && !held.contains("vendor"),
        "{held}"
    );
    let modified = || fs::metadata(scratch.0.join(other)).unwrap().modified().unwrap();
    let before = modified();
    for args in [&["why", "lock"][..], &["why", "package", "alpha"]] {
        let why = run(args);
        assert!(
            why.contains("patch.local") && why.contains("beta") && why.contains("1.9.0"),
            "{why}"
        );
    }
    // The patch can stop matching without a member edit. The transitive edge still identifies the reason.
    vendor("2.0.0");
    let unused = scratch.sr("registry", &["lock"]);
    let error = text(&unused.stderr);
    assert_eq!(unused.status.code(), Some(1), "{error}");
    assert!(
        error.contains("SR6013")
            && error.contains("`beta` requires `alpha ^1`")
            && error.contains("the version requirement excludes"),
        "{error}"
    );
    vendor("1.9.1");
    run(&["lock"]);
    assert!(
        scratch
            .read("project/subrosa.lock")
            .contains("[package.\"alpha 1 (path ../vendor)\"]\nversion = \"1.9.1\"")
    );
    run(&["lock", "--locked"]);
    assert_eq!((scratch.read(other), modified()), (held, before));
    // A global entry can be used in only the default domain. A direct path in either domain is not a use.
    scratch.write("project/tools/subrosa.toml", "[package]\nname='tools'\n");
    manifest("version='1'");
    run(&["lock"]);
    scratch.write(
        "project/app/subrosa.toml",
        "[package]\nname='app'\n[deps]\nalpha={path='../../vendor'}\n",
    );
    let refused = scratch.sr("registry", &["lock"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(text(&refused.stderr).contains("SR6013"), "{}", text(&refused.stderr));
}

/// Contract: a fork names its own package by path, so a patch of that package is in use, although no registry edge takes
/// it. The lock keeps the evidence, and `sr why` gives it. Catches SR6013 for two patches from one fork, of which one
/// needs the other. Oracle: `Resolve::register_used_patches` of Cargo (a patch is unused when the graph lacks its
/// package), and the fixture by hand.
#[test]
fn a_fork_uses_the_patch_of_its_own_package() {
    let scratch = Scratch::new("fork-patch", "");
    let up = scratch.0.join("up");
    scratch.write("up/Cargo.toml", "[workspace]\nmembers = [\"alpha\", \"beta\"]\n");
    scratch.write(
        "up/alpha/Cargo.toml",
        "[package]\nname = \"alpha\"\nversion = \"1.9.0\"\n",
    );
    scratch.write("up/alpha/src/lib.rs", "");
    scratch.write(
        "up/beta/Cargo.toml",
        "[package]\nname = \"beta\"\nversion = \"0.3.9\"\n\n[dependencies]\nalpha = { path = \"../alpha\" }\n",
    );
    scratch.write("up/beta/src/lib.rs", "");
    git::run(&up, &["init", "-q"]);
    git::run(&up, &["add", "-A"]);
    git::run(&up, &["commit", "-q", "-m", "fork"]);
    let (url, rev) = (git::file_url(&up), git::run(&up, &["rev-parse", "HEAD"]));
    let fork = format!("{{ git = \"{url}\", rev = \"{rev}\" }}");
    scratch.write(
        "project/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\n\n[patch]\nalpha = {fork}\nbeta = {fork}\n"),
    );
    for args in [&["lock"][..], &["lock", "--locked"]] {
        let locked = scratch.sr("registry", args);
        assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    }
    let why = text(&scratch.sr("registry", &["why", "package", "alpha"]).stdout);
    let edge = format!("`patch.alpha` – `beta` names this source and selects `alpha 1.9.0 (git {url} rev {rev})`");
    assert!(why.contains(&edge), "{why}");
}

/// A partial build cannot disprove global use. A later feature edit can activate a previously absent patch edge.
/// The full lock must reject an inactive replacement and preserve both existing locks.
#[test]
fn an_optional_patch_joins_the_lock_only_after_activation() {
    let scratch = Scratch::new("optional-patch", "");
    scratch.write(
        "project/subrosa.toml",
        "[workspace]\nmembers=['app','tools']\n[domains.tools]\nmembers=['tools']\n[patch]\nalpha={path='../alpha'}\n",
    );
    scratch.write("project/app/subrosa.toml", "[package]\nname='app'\n");
    scratch.write("project/app/src/lib.rs", "");
    scratch.write("alpha/Cargo.toml", "[package]\nname='alpha'\nversion='1.8.0'\n");
    scratch.write("alpha/src/lib.rs", "");
    scratch.write(
        "beta/Cargo.toml",
        "[package]\nname='beta'\nversion='0.3.1'\n[dependencies]\nalpha={version='1',optional=true}\n[features]\nextra=['dep:alpha']\n",
    );
    scratch.write("beta/src/lib.rs", "");
    let tools = |extra: &str| {
        scratch.write(
            "project/tools/subrosa.toml",
            &format!("[package]\nname='tools'\n[deps]\nbeta={{path='../../beta'{extra}}}\n"),
        )
    };
    tools("");
    let stable = format!("toolchains.stable={}", pinned::sysroot());
    let partial = scratch.sr("absent", &["--set", &stable, "build", "-p", "app"]);
    assert_eq!(partial.status.code(), Some(0), "{}", text(&partial.stderr));
    assert!(!scratch.0.join("project/subrosa.tools.lock").exists());
    let root = scratch.read("project/subrosa.lock");
    let unused = scratch.sr("absent", &["lock"]);
    assert_eq!(unused.status.code(), Some(1));
    assert!(text(&unused.stderr).contains("SR6013"), "{}", text(&unused.stderr));
    assert!(!scratch.0.join("project/subrosa.tools.lock").exists());
    tools(",features=['extra']");
    let selected = scratch.sr("absent", &["lock"]);
    assert_eq!(selected.status.code(), Some(0), "{}", text(&selected.stderr));
    let other = scratch.read("project/subrosa.tools.lock");
    assert!(
        other.contains("[package.\"alpha 1 (path ../alpha)\"]\nversion = \"1.8.0\"")
            && other.contains("`beta` requires `alpha ^1`"),
        "{other}"
    );
    tools("");
    let unused = scratch.sr("absent", &["lock"]);
    assert_eq!(unused.status.code(), Some(1));
    assert!(text(&unused.stderr).contains("SR6013"), "{}", text(&unused.stderr));
    assert_eq!(scratch.read("project/subrosa.lock"), root);
    assert_eq!(scratch.read("project/subrosa.tools.lock"), other);
}

/// Contract: unused root patches cause SR6013. `[policy.allow] duplicates` entries
/// naming absent solution buckets cause SR6005. Each fails the resolve, and no lock is written. Replacement entries
/// set required-package records' sources. Matching duplicate allowances suppress warnings. The lock holds each
/// `[patch]` entry and each allow entry as inputs. Catches accepted or merely printed stale-entry
/// errors, ignored entries, lost entries, and invalid TOML. Also catches crates-io entries applying to arbitrary
/// crates-io records. Oracle: the fixture, read by hand.
#[test]
fn an_entry_that_matches_nothing_fails() {
    // A registry entry keeps the versions that it matches. `beta` takes `alpha ^1`, so the entry of `alpha` is used.
    let patch = "\n[patch]\nalpha = { version = \"=1.0.0\" }\ngamma = { path = \"../vendor/gamma\" }\n";
    let scratch = Scratch::new("patch", &format!("beta = \"0.3\"\n{patch}"));
    scratch.write(
        "vendor/gamma/Cargo.toml",
        "[package]\nname = \"gamma\"\nversion = \"1.5.0\"\nedition = \"2021\"\n",
    );
    scratch.write("vendor/gamma/src/lib.rs", "");
    let unused = scratch.sr("registry", &["lock"]);
    let stderr = text(&unused.stderr);
    let message = "error[SR6013]: the `[patch]` entry `gamma` matches nothing in the resolved graph\n";
    assert_eq!(
        (unused.status.code(), stderr.starts_with(message)),
        (Some(1), true),
        "{stderr}"
    );
    assert!(!scratch.0.join("project/subrosa.lock").exists());
    // A registry entry is used only by a record of its name: `alpha` and `beta` come from `crates-io`, and no record is
    // `gamma`.
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\n\n[patch]\ngamma = { version = \"1\" }\n",
    );
    let stderr = text(&scratch.sr("registry", &["lock"]).stderr);
    assert!(stderr.starts_with(message), "{stderr}");
    assert!(!scratch.0.join("project/subrosa.lock").exists());
    scratch.write(
        "project/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\ngamma = \"1\"\n{patch}"),
    );
    let used = scratch.sr("registry", &["lock"]);
    assert_eq!(
        text(&used.stdout),
        "subrosa.lock: added alpha 1 1.0.0\nsubrosa.lock: added beta 0.3 0.3.1\nsubrosa.lock: added gamma 1 (path ../vendor/gamma) 1.5.0\n",
        "{}",
        text(&used.stderr)
    );
    let lock = scratch.read("project/subrosa.lock");
    let patched = "\n[patch]\nalpha = { version = \"=1.0.0\", registry = \"crates-io\" }\ngamma = { path = \"../vendor/gamma\" }\n";
    assert!(lock.contains(patched), "{lock}");

    fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
    let allow =
        "\n[[policy.allow.duplicates]]\npackage = \"alpha\"\nbuckets = [\"1\", \"2\"]\nreason = \"two lines\"\n";
    scratch.write(
        "project/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\n{allow}"),
    );
    let stale = scratch.sr("registry", &["lock"]);
    let stderr = text(&stale.stderr);
    let message = "error[SR6005]: the entry of `alpha` in `[policy.allow] duplicates` names a bucket that no solution \
                   holds: 2\n";
    assert_eq!(
        (stale.status.code(), stderr.starts_with(message)),
        (Some(1), true),
        "{stderr}"
    );
    assert!(!scratch.0.join("project/subrosa.lock").exists());
    scratch.write(
        "project/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\nalpha = \"2\"\nbeta = \"0.3\"\n{allow}"),
    );
    let allowed = scratch.sr("registry", &["lock"]);
    assert_eq!(
        (allowed.status.code(), text(&allowed.stderr).contains("SR6004")),
        (Some(0), false),
        "{}",
        text(&allowed.stderr)
    );
    let lock = scratch.read("project/subrosa.lock");
    let allow = "allow = [\n { rule = \"duplicates\", package = \"alpha\", buckets = [\"1\", \"2\"] },\n]\n";
    assert!(lock.contains(allow), "{lock}");
}

/// Contract: an entry of `[policy.allow] duplicates` holds for each lock domain and each tool of the project. One
/// solution can lack a bucket of the entry while another holds it. A bucket that no solution holds is SR6005, and no
/// lock changes. An expired entry gives SR6003 instead. From an import, the entry warns one time, and the locks change.
/// Catches a domain or a tool that fails on the allowed duplicate of another. Oracle: the fixture, read by hand.
#[test]
fn an_allowed_duplicate_holds_for_each_domain_and_tool() {
    let scratch = Scratch::new("allow-domains", "");
    for (member, deps) in [("app", "alpha = '2'\nbeta = '0.3'\n"), ("guest", "alpha = '1'\n")] {
        let manifest = format!("[package]\nname = '{member}'\n\n[deps]\n{deps}");
        scratch.write(&format!("project/{member}/subrosa.toml"), &manifest);
        scratch.write(&format!("project/{member}/src/lib.rs"), "");
    }
    let lock = |entry: &str, args: &[&str]| {
        scratch.write(
            "project/subrosa.toml",
            &format!(
                "[workspace]\nmembers = ['app', 'guest']\n\n[domains.guest]\nmembers = ['guest']\n\n\
                 [tools]\nalpha = '1'\n\n[[policy.allow.duplicates]]\npackage = 'alpha'\n{entry}\n"
            ),
        );
        let run = scratch.sr("registry", args);
        (run.status.code(), text(&run.stderr))
    };
    for args in [&["lock"][..], &["lock", "--locked"]] {
        let (code, stderr) = lock("buckets = ['1', '2']\nreason = 'two lines'", args);
        assert_eq!((code, stderr.contains("[SR60")), (Some(0), false), "{stderr}");
    }
    let locks = || ["project/subrosa.lock", "project/subrosa.guest.lock"].map(|file| scratch.read(file));
    let held = locks();
    let (code, stderr) = lock("buckets = ['1', '3']\nreason = 'two lines'", &["lock"]);
    let stale =
        "[SR6005]: the entry of `alpha` in `[policy.allow] duplicates` names a bucket that no solution holds: 3\n";
    assert_eq!(
        (code, stderr.starts_with(&format!("error{stale}"))),
        (Some(1), true),
        "{stderr}"
    );
    assert_eq!(locks(), held);
    let (code, stderr) = lock(
        "buckets = ['1', '3']\nreason = 'two lines'\nexpires = 2026-01-01",
        &["lock"],
    );
    assert_eq!(
        (code, stderr.contains("[SR6003]"), stderr.contains("[SR6005]")),
        (Some(0), true, false),
        "{stderr}"
    );
    let (code, stderr) = lock("buckets = ['1', '2', '3']\nreason = 'imported'", &["lock"]);
    assert_eq!(
        (code, stderr.matches(&format!("warning{stale}")).count()),
        (Some(0), 1),
        "{stderr}"
    );
}

/// Contract: `default` takes the newest versions, also above `rust-version`. Named `msrv
/// <bound>` solutions resolve non-test requirements within each member's bound. Writes only records differing from
/// `default`. A promise that does not hold is SR6014, a warning, and the lock keeps `default` with no table of the
/// solution. The release of the `build` toolchain bounds `default`. `sr update` bounds `default` by the release of
/// the record that it writes. Each table of each side of a read lock gives the checksum of each version of a source.
/// Each complete solution meets it, else SR6011, and the lock keeps its bytes. Catches MSRV
/// bounds on `default`, test dependencies within promises (`gamma` needs rustc 1.90), and repeated `default` blocks.
/// Catches promise failures failing locks or lacking proofs. Also catches defaults above their toolchains and updates
/// bounding defaults by replaced toolchains. Catches unchecked `msrv` results, unread solution tables or sides, and a
/// version of another source taken for the same version. Oracle: the fixture, traced by hand.
#[test]
fn the_msrv_solution_proves_rust_version_beside_default() {
    let scratch = Scratch::new("msrv", "");
    let manifest = |bound: &str| {
        format!(
            "[package]\nname = \"app\"\nrust-version = \"{bound}\"\n\n[deps]\nbeta = \"0.3\"\n\n[test-deps]\ngamma = \"1\"\n"
        )
    };
    let line = |version: &str, digit: char, rust: &str| {
        format!(
            "{{\"name\":\"alpha\",\"vers\":\"{version}\",\"deps\":[],\"cksum\":\"{}{digit}\",\"features\":{{}},\"yanked\":false,\"rust_version\":\"{rust}\",\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            "a".repeat(63)
        )
    };
    scratch.write(
        "registry/al/ph/alpha",
        &(line("1.0.0", '1', "1.70") + &line("1.1.0", '2', "1.85")),
    );
    let gamma = scratch
        .read("registry/ga/mm/gamma")
        .replace("\"features\"", "\"rust_version\":\"1.90\",\"features\"");
    scratch.write("registry/ga/mm/gamma", &gamma);
    scratch.write("project/subrosa.toml", &manifest("1.80"));
    let first = scratch.sr("registry", &["lock"]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    let locked = |bound: &str, msrv: &str| {
        format!(
            "version = \"1.0\"\n\n[options]\nduplicates = \"deny-public\"\nmin-publish-age = \"1 week\"\n\n\
             [member.app]\ndir = \"\"\nrust-version = \"{bound}\"\nrequires.deps = [\n {{ key = \"deps.beta\", version = \
             \"^0.3\" }},\n]\nrequires.test-deps = [\n {{ key = \"test-deps.gamma\", version = \"^1\" }},\n]\n\n\
             [package.\"alpha 1\"]\nversion = \"1.1.0\"\nsha256 = \"{}\"\n\n\
             [package.\"beta 0.3\"]\nversion = \"0.3.1\"\nsha256 = \"{}\"\ndeps = [\n \"alpha\",\n]\n\n\
             [package.\"gamma 1\"]\nversion = \"1.0.0\"\nsha256 = \"{}\"\n{msrv}",
            checksum('2'),
            checksum('5'),
            checksum('6'),
        )
    };
    let proved = format!(
        "\n[solution.\"msrv 1.80.0\"]\n\n[solution.\"msrv 1.80.0\".\"alpha 1\"]\nversion = \"1.0.0\"\nsha256 = \"{}\"\n\n\
         [bindings.\"msrv 1.80.0\"]\napp = [\n \"beta\",\n]\n",
        checksum('1')
    );
    assert_eq!(scratch.read("project/subrosa.lock"), locked("1.80.0", &proved));

    // Each table of each side of the lock gives the checksum of its versions. Each complete solution meets it, else
    // SR6011, and the lock keeps its bytes. Two sides that agree and a version of another source refuse nothing.
    let sum = |digit: char| format!("sha256 = \"{}\"\n", checksum(digit));
    let merged = |ours: char, theirs: char, extra: &str| {
        let sides = format!("<<<<<<< ours\n{}=======\n{}>>>>>>> theirs\n", sum(ours), sum(theirs));
        locked("1.80.0", &(proved.replace(&sum('1'), &sides) + extra))
    };
    let refused = "error[SR6011]: the checksum of `alpha 1.0.0` in `subrosa.lock` differs from the index\n";
    let refuses = |args: &[&str]| {
        let held = fs::read(scratch.0.join("project/subrosa.lock")).unwrap();
        let output = scratch.sr("registry", args);
        let stderr = text(&output.stderr);
        assert_eq!(
            (output.status.code(), stderr.starts_with(refused)),
            (Some(1), true),
            "{args:?}: {stderr}"
        );
        assert_eq!(fs::read(scratch.0.join("project/subrosa.lock")).unwrap(), held);
    };
    for (ours, theirs) in [('1', '8'), ('8', '1')] {
        scratch.write("project/subrosa.lock", &merged(ours, theirs, ""));
        refuses(&["lock"]);
    }
    let corp = format!(
        "\n[solution.\"msrv 1.80.0\".\"alpha 1 (registry corp)\"]\nversion = \"1.0.0\"\n{}",
        sum('8')
    );
    scratch.write("project/subrosa.lock", &merged('1', '1', &corp));
    let agreed = scratch.sr("registry", &["lock"]);
    assert_eq!(
        (agreed.status.code(), text(&agreed.stdout)),
        (Some(0), String::new()),
        "{}",
        text(&agreed.stderr)
    );
    assert_eq!(scratch.read("project/subrosa.lock"), locked("1.80.0", &proved));
    // The index gives `alpha 1.0.0` another checksum. An update solves `msrv 1.80.0` again. A requirement moves the
    // version into `default`.
    let alpha = |digit: char| line("1.0.0", digit, "1.70") + &line("1.1.0", '2', "1.85");
    scratch.write("registry/al/ph/alpha", &alpha('9'));
    refuses(&["update"]);
    let pinned = manifest("1.80").replace("[deps]\n", "[deps]\nalpha = \"~1.0\"\n");
    scratch.write("project/subrosa.toml", &pinned);
    refuses(&["lock"]);
    scratch.write("registry/al/ph/alpha", &alpha('1'));

    scratch.write("project/subrosa.toml", &manifest("1.60"));
    let broken = scratch.sr("registry", &["lock"]);
    let stderr = text(&broken.stderr);
    // The warning gives the proof of the promise as notes.
    assert_eq!(
        (
            broken.status.code(),
            stderr.contains("warning[SR6014]"),
            stderr.contains("needs rustc 1.70.0, above `rust-version` 1.60.0")
        ),
        (Some(0), true, true),
        "{stderr}"
    );
    assert_eq!(
        scratch.read("project/subrosa.lock"),
        locked("1.60.0", "\n[bindings.\"msrv 1.60.0\"]\napp = []\n")
    );

    // The `build` toolchain of the dist fixture is 1.99.1, so `default` leaves `alpha 1.2.0`, which needs 1.100.
    let newer = line("1.2.0", '7', "1.100");
    scratch.write("registry/al/ph/alpha", &(scratch.read("registry/al/ph/alpha") + &newer));
    let dist = format!(
        "dist={}",
        crate::support::scratch::root().join("tests/fixtures/dist").display()
    );
    scratch.forget();
    fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
    let built = scratch.sr("registry", &["lock", "--set", &dist]);
    assert_eq!(built.status.code(), Some(0), "{}", text(&built.stderr));
    let lock = scratch.read("project/subrosa.lock");
    let alpha = format!(
        "[package.\"alpha 1\"]\nversion = \"1.1.0\"\nsha256 = \"{}\"\n",
        checksum('2')
    );
    assert!(lock.contains("release = \"1.99.1\"") && lock.contains(&alpha), "{lock}");
    // `sr update` moves the build toolchain to 1.100.0, and the new release bounds `default`: `alpha` moves to 1.2.0.
    let next = format!(
        "dist={}",
        crate::support::scratch::root()
            .join("tests/fixtures/dist-next")
            .display()
    );
    let updated = scratch.sr("registry", &["update", "--set", &next]);
    assert_eq!(
        text(&updated.stdout),
        "subrosa.lock: moved toolchain build 1.99.1 to 1.100.0\nsubrosa.lock: moved alpha 1 1.1.0 to 1.2.0\n",
        "{}",
        text(&updated.stderr)
    );
}

/// Contract: each member's `rust-version` is its own promise. Members with different bounds get one
/// `msrv` solution each, over their own requirements. A resolve keeps each version of an `msrv` block that its bound
/// still allows. Catches the lowest bound applied to all members, holding `new` at `alpha 1.0.0`
/// although 1.90 permits `1.1.0`. Catches lost MSRV versions or versions from other bounds. Oracle: the fixture and
/// the lock rules of what a resolve moves, traced by hand.
#[test]
fn each_rust_version_has_its_own_msrv_solution() {
    let scratch = Scratch::new("bounds", "");
    let line = |version: &str, digit: char, rust: &str| {
        format!(
            "{{\"name\":\"alpha\",\"vers\":\"{version}\",\"deps\":[],\"cksum\":\"{}{digit}\",\"features\":{{}},\"yanked\":false,\"rust_version\":\"{rust}\",\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            "a".repeat(63)
        )
    };
    let lines = [
        line("1.0.0", '1', "1.70"),
        line("1.1.0", '2', "1.85"),
        line("1.2.0", '7', "1.100"),
    ];
    scratch.write("registry/al/ph/alpha", &lines.concat());
    scratch.write("project/subrosa.toml", "[workspace]\nmembers = [\"old\", \"new\"]\n");
    for (name, bound) in [("old", "1.75"), ("new", "1.90")] {
        let manifest = format!("[package]\nname = \"{name}\"\nrust-version = \"{bound}\"\n\n[deps]\nalpha = \"1\"\n");
        scratch.write(&format!("project/{name}/subrosa.toml"), &manifest);
    }
    let locked = scratch.sr("registry", &["lock"]);
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    let lock = scratch.read("project/subrosa.lock");
    let solution = |bound: &str, version: &str, digit: char| {
        format!(
            "[solution.\"msrv {bound}\"]\n\n[solution.\"msrv {bound}\".\"alpha 1\"]\nversion = \"{version}\"\nsha256 = \"{}\"\n",
            checksum(digit)
        )
    };
    let bindings = "\n[bindings.\"msrv 1.75.0\"]\nold = [\n \"alpha\",\n]\n\n[bindings.\"msrv 1.90.0\"]\nnew = [\n \"alpha\",\n]\n";
    let tail = solution("1.75.0", "1.0.0", '1') + "\n" + &solution("1.90.0", "1.1.0", '2') + bindings;
    assert!(lock.ends_with(&tail), "{lock}");
    // A resolve keeps the version of each `msrv` block that its bound allows: `1.0.5` fits
    // 1.75 too. A new test dependency of `old` is outside each promise, so no record of a block moves.
    scratch.write("registry/al/ph/alpha", &(lines.concat() + &line("1.0.5", '8', "1.75")));
    scratch.write(
        "project/old/subrosa.toml",
        "[package]\nname = \"old\"\nrust-version = \"1.75\"\n\n[deps]\nalpha = \"1\"\n\n[test-deps]\ngamma = \"1\"\n",
    );
    let relocked = scratch.sr("registry", &["lock"]);
    assert_eq!(relocked.status.code(), Some(0), "{}", text(&relocked.stderr));
    let lock = scratch.read("project/subrosa.lock");
    assert!(
        lock.contains("[package.\"gamma 1\"]") && lock.ends_with(&tail),
        "{lock}"
    );
}

/// Contract: each line of a lock holds what one entry of a manifest writes. Shared
/// requirements use one `[shared]` line with version and source. Each member use records only its own keys. So an
/// edit of the shared requirement changes one line, and an edit of a use changes the line of its member alone. The
/// lines keep the order of the manifest, and a reorder alone replays and writes nothing. A move of a use between
/// `[deps]` and `[test-deps]`, and an edit of a line of `[shared]`, are changes of the input, which `--locked` names.
/// A use that turns on the default features of a shared requirement writes `default-features = true` after its
/// features. Catches versions on uses, use keys on shared lines, and edits affecting other lines. Catches textual
/// sorting, reorders writing locks or failing `--locked`, and moves or edits replaying unchanged. Catches the key of
/// raised defaults in another place of its line. Oracle: the fixture and the grammar of the lock, read by hand.
#[test]
fn a_shared_requirement_is_one_line() {
    let scratch = Scratch::new("shared", "");
    let alpha = scratch
        .read("registry/al/ph/alpha")
        .replace("\"features\":{}", "\"features\":{\"std\":[]}");
    scratch.write("registry/al/ph/alpha", &alpha);
    let workspace = |members: &str, version: &str| {
        let root = format!("[workspace]\nmembers = [{members}]\n\n[workspace.deps]\nalpha = \"{version}\"\n");
        scratch.write("project/subrosa.toml", &root);
    };
    let member = |name: &str, table: &str, deps: &str| {
        let manifest = format!("[package]\nname = \"{name}\"\n\n[{table}]\n{deps}");
        scratch.write(&format!("project/{name}/subrosa.toml"), &manifest);
    };
    let refused = |change: &str| {
        let output = scratch.sr("registry", &["lock", "--locked"]);
        let stderr = text(&output.stderr);
        assert_eq!(
            (output.status.code(), stderr.contains(change)),
            (Some(1), true),
            "{stderr}"
        );
    };
    let locked = || {
        let locked = scratch.sr("registry", &["lock"]);
        assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
        scratch.read("project/subrosa.lock")
    };
    member("a", "deps", "beta = \"0.3\"\nalpha = true\n");
    member("b", "test-deps", "alpha = true\n");
    member("c", "deps", "alpha = [\"std\"]\n");
    workspace("\"a\", \"b\", \"c\"", "1");
    let lock = locked();
    let shared = "\n[shared]\nrequires = [\n { key = \"workspace.deps.alpha\", version = \"^1\" },\n]\n";
    let a = "[member.a]\ndir = \"a\"\nrequires.deps = [\n { key = \"deps.beta\", version = \"^0.3\" },\n \
             { key = \"deps.alpha\" },\n]\n";
    let b = "[member.b]\ndir = \"b\"\nrequires.test-deps = [\n { key = \"test-deps.alpha\" },\n]\n";
    let c = "[member.c]\ndir = \"c\"\nrequires.deps = [\n { key = \"deps.alpha\", features = [\"std\"] },\n]\n";
    for part in [shared, a, b, c] {
        assert!(lock.contains(part), "{part}\n{lock}");
    }
    // A reorder of the entries of `a` changes no input.
    member("a", "deps", "alpha = true\nbeta = \"0.3\"\n");
    assert_eq!(scratch.sr("registry", &["lock", "--locked"]).status.code(), Some(0));
    assert_eq!(
        (locked(), scratch.read("project/subrosa.lock")),
        (lock.clone(), lock.clone())
    );
    workspace("\"a\", \"b\", \"c\"", "1.1");
    refused("changed: `[shared]`: { key = \"workspace.deps.alpha\", version = \"^1.1\" }");
    workspace("\"a\", \"b\", \"c\"", "1");
    member("b", "deps", "alpha = true\n");
    refused("changed: `b`: { key = \"deps.alpha\" }");
    // A use that takes `std` changes the line of its member alone. A write takes the order of the manifest of now.
    member("a", "deps", "beta = \"0.3\"\nalpha = true\n");
    member("b", "test-deps", "alpha = [\"std\"]\n");
    let edited = locked();
    let b =
        "[member.b]\ndir = \"b\"\nrequires.test-deps = [\n { key = \"test-deps.alpha\", features = [\"std\"] },\n]\n";
    let changed: Vec<&str> = (edited.lines().zip(lock.lines()))
        .filter(|(edited, lock)| edited != lock)
        .map(|(edited, _)| edited)
        .collect();
    assert_eq!(
        (edited.contains(b), edited.lines().count(), changed),
        (
            true,
            lock.lines().count(),
            vec![" { key = \"test-deps.alpha\", features = [\"std\"] },"]
        )
    );
    // A use that turns on the default features that the shared requirement turns off writes that after its features.
    let root = "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n\n[workspace.deps]\n\
                alpha = { version = \"1\", default-features = false }\n";
    scratch.write("project/subrosa.toml", root);
    member(
        "c",
        "deps",
        "alpha = { features = [\"std\"], default-features = true }\n",
    );
    let raised = locked();
    let c = "[member.c]\ndir = \"c\"\nrequires.deps = [\n \
             { key = \"deps.alpha\", features = [\"std\"], default-features = true },\n]\n";
    assert!(raised.contains(c), "{c}\n{raised}");
}

/// Contract: `requires` names each table one time, so `sr` reads the lock that it wrote. Two crates of different kinds
/// can share a name, with another crate between them. Catches a second table of that name: no later command can read
/// such a lock. Oracle: the fixture and the grammar of TOML, read by hand.
#[test]
fn two_crates_of_one_name_share_a_table_of_the_lock() {
    let scratch = Scratch::new(
        "kinds",
        "\n[crates.\"test:client\"]\npath = \"tests/client.rs\"\ndeps = { alpha = \"1\" }\n\n\
         [crates.\"test:deep\"]\npath = \"tests/deep.rs\"\ndeps = { beta = \"0.3\" }\n\n\
         [crates.\"example:client\"]\npath = \"examples/client.rs\"\ndeps = { gamma = \"1\" }\n",
    );
    for path in ["tests/client.rs", "tests/deep.rs", "examples/client.rs"] {
        scratch.write(&format!("project/{path}"), "");
    }
    let locked = scratch.sr("registry", &["lock"]);
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    let member = "[member.app]\ndir = \"\"\nrequires.\"crates.client.deps\" = [\n \
                  { key = \"crates.client.deps.alpha\", version = \"^1\" },\n \
                  { key = \"crates.client.deps.gamma\", version = \"^1\" },\n]\n\
                  requires.\"crates.deep.deps\" = [\n { key = \"crates.deep.deps.beta\", version = \"^0.3\" },\n]\n";
    let lock = scratch.read("project/subrosa.lock");
    assert!(lock.contains(member), "{lock}");
    scratch.forget();
    let read = scratch.sr("registry", &["lock", "--locked"]);
    assert_eq!(read.status.code(), Some(0), "{}", text(&read.stderr));
}

/// Contract: branches whose manifests merge with plain git also merge their locks. The merged
/// lock matches the merged manifests. In the first merge, one branch bumps a shared requirement, and the other bumps
/// another and edits a use of the first. In the second (uv), one branch gives a shared requirement its features in
/// `[workspace.deps]`, and the other removes the next use of the member. Catches textual sorting that places `alpha`
/// beside `beta` despite intervening manifest `gamma`. Catches uses holding shared versions or features, causing both
/// branches to edit one line. Catches missing shared features on uses. Oracle: `git merge-file`, an independent
/// merge, of the manifests and of the locks.
#[test]
fn locks_merge_where_their_manifests_merge() {
    let scratch = Scratch::new("merges", "");
    let alpha = scratch
        .read("registry/al/ph/alpha")
        .replace("\"features\":{}", "\"features\":{\"std\":[]}");
    scratch.write("registry/al/ph/alpha", &alpha);
    let root = |alpha: &str, beta: &str| {
        format!(
            "[workspace]\nmembers = [\"c\"]\n\n[workspace.deps]\nbeta = \"{beta}\"\ngamma = \"1\"\nalpha = {alpha}\n"
        )
    };
    let side = |name: &str, (alpha, beta, uses): (&str, &str, &str)| {
        scratch.write("project/subrosa.toml", &root(alpha, beta));
        scratch.write(
            "project/c/subrosa.toml",
            &format!("[package]\nname = \"c\"\n\n[deps]\n{uses}"),
        );
        let locked = scratch.sr("registry", &["lock"]);
        assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
        for file in ["subrosa.toml", "c/subrosa.toml", "subrosa.lock"] {
            let text = scratch.read(&format!("project/{file}"));
            scratch.write(&format!("merge/{}/{name}", file.replace('/', "-")), &text);
        }
    };
    let uses = |alpha: &str, beta: bool| {
        let beta = if beta { "beta = true\n" } else { "" };
        format!("alpha = {alpha}\n{beta}gamma = true\n")
    };
    let merges = [
        [
            ("\"1\"", "0.3", uses("true", true)),
            ("\"1.1\"", "0.3", uses("true", true)),
            ("\"1\"", "0.3.1", uses("[\"std\"]", true)),
            ("\"1.1\"", "0.3.1", uses("[\"std\"]", true)),
        ],
        [
            ("\"1\"", "0.3", uses("true", true)),
            ("{ version = \"1\", features = [\"std\"] }", "0.3", uses("true", true)),
            ("\"1\"", "0.3", uses("true", false)),
            ("{ version = \"1\", features = [\"std\"] }", "0.3", uses("true", false)),
        ],
    ];
    for sides in merges {
        for (name, (alpha, beta, uses)) in ["base", "ours", "theirs", "both"].into_iter().zip(&sides) {
            side(name, (alpha, beta, uses));
        }
        for file in ["subrosa.toml", "c-subrosa.toml", "subrosa.lock"] {
            let merged = Command::new("git")
                .args(["merge-file", "-p", "ours", "base", "theirs"])
                .current_dir(scratch.0.join("merge").join(file))
                .output()
                .unwrap();
            let expected = scratch.read(&format!("merge/{file}/both"));
            assert_eq!(
                (merged.status.code(), text(&merged.stdout)),
                (Some(0), expected),
                "{file}: {sides:?}"
            );
        }
    }
    // The features of `[workspace.deps]` reach each use, and the use writes none of them.
    let lock = scratch.read("merge/subrosa.lock/both");
    let shared = " { key = \"workspace.deps.alpha\", version = \"^1\", features = [\"std\"] },\n";
    let member = "requires.deps = [\n { key = \"deps.alpha\" },\n { key = \"deps.gamma\" },\n]\n";
    assert!(lock.contains(shared) && lock.contains(member), "{lock}");
}

/// Contract: a root `[patch]` entry that gives a package the directory of a member says that the member is that
/// package. An index edge on it binds the member, with no record, and such an entry is never stale (SR6013).
/// Path-package edges that target members bind those members, also optional edges that features enable. A direct
/// registry requirement can bind a patched member without a record. Other requirements keep their explanation keys. A
/// requirement outside the member version keeps its registry. Catches registry copies of members and member patches
/// reported stale. Catches dropped optional member edges, which cause feature conflicts, and validators that reject
/// those edges. Catches the rejection of a direct member, and a read of the metadata of a member, which fails and so
/// drops the lock from the state of the run. Oracle: the fixture and the query graph, traced by hand.
#[test]
fn a_patch_to_a_member_binds_the_member() {
    let scratch = Scratch::new("member-patch", "");
    // The view names the toolchain, so the project pins one.
    let pin = pinned::channel();
    scratch.write(
        "project/subrosa.toml",
        &format!(
            "[workspace]\nmembers = [\"alpha\", \"app\", \"gamma\"]\n\n[patch]\nalpha = {{ path = \"alpha\" }}\n\
             gamma = {{ path = \"gamma\" }}\n\n[toolchain]\nchannel = \"{pin}\"\n"
        ),
    );
    scratch.write(
        "project/alpha/subrosa.toml",
        "[package]\nname = \"alpha\"\nversion = \"1.5.0\"\n",
    );
    scratch.write(
        "project/gamma/subrosa.toml",
        "[package]\nname = \"gamma\"\nversion = \"1.0.0\"\n",
    );
    scratch.write(
        "project/app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nalpha = { version = \"1\", registry = \"crates-io\" }\n\
         beta = \"0.3\"\ndep = { path = \"../../vendor/dep\", features = [\"member\"] }\n",
    );
    scratch.write(
        "vendor/dep/Cargo.toml",
        "[package]\nname = \"dep\"\nversion = \"1.0.0\"\n\n[features]\nmember = [\"dep:gamma\"]\n\n\
         [dependencies]\ngamma = { path = \"../../project/gamma\", optional = true }\n",
    );
    scratch.write("vendor/dep/src/lib.rs", "");
    let locked = scratch.sr("registry", &["lock"]);
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    let lock = scratch.read("project/subrosa.lock");
    let records = format!(
        "[package.\"beta 0.3\"]\nversion = \"0.3.1\"\nsha256 = \"{}\"\n\n\
         [package.\"dep 1 (path ../vendor/dep)\"]\nversion = \"1.0.0\"\n",
        checksum('5')
    );
    assert!(
        lock.ends_with(&records) && !lock.contains("[package.\"alpha") && !lock.contains("[package.\"gamma"),
        "{lock}"
    );
    // The resolve reads no metadata of a member, so no failed read drops the lock from the state. A view that resolves
    // the lock keeps it, and the next view computes nothing again: the view reads the request of each domain after the
    // lock write, so it already took the toolchain that the new lock pins.
    let recomputed = |scratch: &Scratch| {
        let view = text(
            &scratch
                .sr("registry", &["query", "--view", "resolved", "--explain"])
                .stdout,
        );
        let recomputed =
            (view.lines()).find_map(|line| line.split_once(": ").filter(|(head, _)| head.starts_with("recomputed")));
        let kinds: Vec<String> = recomputed
            .map(|(_, list)| {
                list.split("), ")
                    .filter_map(|query| query.split_once('(').map(|(kind, _)| kind.to_owned()))
                    .collect()
            })
            .unwrap_or_default();
        (kinds, view)
    };
    fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
    let (_, view) = recomputed(&scratch);
    assert_eq!(scratch.read("project/subrosa.lock"), lock, "{view}");
    let (kinds, view) = recomputed(&scratch);
    assert_eq!(kinds, Vec::<String>::new(), "{view}");
    let why = scratch.sr("registry", &["why", "package", "beta", "--format", "json"]);
    let expected = "{\"type\":\"why\",\"file\":\"subrosa.lock\",\"identity\":\"beta 0.3\",\"version\":\"0.3.1\",\
                    \"paths\":[[\"app\",\"beta 0.3.1\"]],\"required\":[\"`app/subrosa.toml` requires `beta ^0.3` at `deps.beta`\"],\
                    \"reasons\":[\"`0.3.1` is the newest version of `beta 0.3.x` that the filters keep\"]}\n";
    assert_eq!(
        (why.status.code(), text(&why.stdout)),
        (Some(0), expected.to_owned()),
        "{}",
        text(&why.stderr)
    );
    let why = scratch.sr("absent", &["why", "package", "alpha"]);
    let explanation = text(&why.stdout);
    assert_eq!(why.status.code(), Some(0), "{}", text(&why.stderr));
    assert!(
        explanation.contains("alpha (member): 1.5.0")
            && explanation.contains("patch.alpha")
            && explanation.contains("selects `alpha 1.5.0 (path alpha)`"),
        "{explanation}"
    );
    let app = scratch
        .read("project/app/subrosa.toml")
        .replace("version = \"1\"", "version = \"2\"");
    scratch.write("project/app/subrosa.toml", &app);
    let locked = scratch.sr("registry", &["lock"]);
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    let registry = format!(
        "[package.\"alpha 2\"]\nversion = \"2.0.0\"\nsha256 = \"{}\"\n\n{records}",
        checksum('3')
    );
    let lock = scratch.read("project/subrosa.lock");
    assert!(lock.ends_with(&registry), "{lock}");
}

/// Contract: a fresh resolve reports fetch, solve, and validation times and counts in its JSON `resolve` record.
/// A lock replay gives no `resolve` record. The guess of a read follows
/// the requirement that named the package, and a guess that no solve reads is waste. A guess counts only when its read
/// starts, so an index with no `config.json` gives no guess. Catches missing
/// resolve reports, incorrect index counts, and replays reported as resolves. Catches guesses selecting newest
/// versions despite requirements selecting older or yanked versions. Also catches locked packages omitted from
/// guesses, omitted waste, and missing or multiplied MSRV-solve counts. Catches reads of an index that has no
/// `config.json`. Oracle: the fixture, read by hand: the resolve reads the index files of `beta` and `alpha`, and never
/// backtracks.
#[test]
fn a_fresh_resolve_reports_its_time() {
    let scratch = Scratch::new("report", "beta = \"0.3\"\n");
    // Two versions of `beta` that `^0.3` never takes, each with an edge to `gamma`: `0.3.2`, which is yanked, and
    // `0.4.0`, outside the bucket.
    let gamma = BETA_0_3_2.replace(r#""name":"alpha""#, r#""name":"gamma""#);
    let yanked = gamma
        .replace("\"yanked\":false", "\"yanked\":true")
        .replace("a8\"", "a9\"");
    let untaken = yanked + &gamma.replace("0.3.2", "0.4.0");
    scratch.write("registry/be/ta/beta", &(scratch.read("registry/be/ta/beta") + &untaken));
    // The `resolve` record of `stdout`, with `N` for each field that timing can change.
    let shape = |stdout: &str| {
        let record = stdout.lines().find(|line| line.starts_with(r#"{"type":"resolve","#));
        record.map(|record| {
            let timed = ["\"fetch\"", "\"solve\"", "\"validate\"", "\"decisions\"", "\"guesses\""];
            let field = |pair: &str| match pair.split_once(':') {
                Some((key, _)) if timed.contains(&key) => format!("{key}:N"),
                _ => pair.to_owned(),
            };
            let fields: Vec<String> = record.trim_end_matches('}').split(',').map(field).collect();
            format!("{}}}", fields.join(","))
        })
    };
    let json = scratch.sr("registry", &["lock", "--format", "json"]);
    let stdout = text(&json.stdout);
    assert_eq!(
        shape(&stdout).as_deref(),
        Some(
            r#"{"type":"resolve","file":"subrosa.lock","fetch":N,"solve":N,"validate":N,"requests":2,"decisions":N,"backtracks":0,"guesses":N,"wasted":0}"#
        ),
        "{stdout}"
    );
    let replay = scratch.sr("none", &["lock", "--format", "json"]);
    assert_eq!(
        (replay.status.code(), text(&replay.stdout)),
        (Some(0), String::new()),
        "{}",
        text(&replay.stderr)
    );
    // Each package of the lock is a guess at once. With two tokens, both reads start before the service takes an ask.
    // Resolving `gamma` needs neither: two wasted guesses.
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\ngamma = \"1\"\n",
    );
    let json = text(
        &scratch
            .sr("registry", &["lock", "--format", "json", "--set", "jobs=2"])
            .stdout,
    );
    assert!(json.contains(r#""backtracks":0,"guesses":2,"wasted":2}"#), "{json}");
    // Each count adds the solve of each `msrv` bound to `default`. Each present variable takes one decision.
    // `msrv 1.80.0` leaves out the test dependency `gamma`: `default` reads 3 index files in 7 decisions, `msrv` 2 in 5.
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\nrust-version = \"1.80\"\n\n[deps]\nbeta = \"0.3\"\n\n[test-deps]\ngamma = \"1\"\n",
    );
    let both = text(&scratch.sr("registry", &["lock", "--format", "json"]).stdout);
    assert!(
        both.contains(r#""requests":5,"decisions":12,"backtracks":0,"#),
        "{both}"
    );
    // A directory with no `config.json` is no index. Each package of the lock is a guess that fails at once, with no
    // read. A manifest with no dependency needs none of them.
    scratch.write("bare/al/ph/alpha", &scratch.read("registry/al/ph/alpha"));
    scratch.write("project/subrosa.toml", "[package]\nname = \"app\"\n");
    let bare = text(&scratch.sr("bare", &["lock", "--format", "json"]).stdout);
    assert!(bare.contains(r#""backtracks":0,"guesses":0,"#), "{bare}");
}

/// Contract: `sr query --view resolved --format json` gives a `view` identity from
/// BLAKE3 of all following lines. Includes real root and store. Marks `sources` and `compiler-facts` missing while
/// trees are absent. Then lists toolchain, first-party packages, and solution path packages without domains. Domains,
/// member bindings, and `default` solution records follow. A member and a record whose package the view holds give the
/// record that each dependency binds, `binds`. A current lock replays with no index read. The human form
/// adds one line for each record. An option that scopes the declared view is SR0004. Catches omitted path packages or
/// records, absent `publish` treated as private, incorrect toolchain origins, and identities over incorrect bytes.
/// Catches index reads during replay and scope filtering of resolved views. Also catches `$CARGO` answers
/// representing crates.io dependencies without sources or with paths. Oracle: fixture and hand-read rules of the
/// toolchain origin and of the Cargo view. The `cargo metadata` manual defines `publish: null` as unrestricted
/// registries.
#[test]
fn the_resolved_view_gives_each_record_of_the_lock() {
    // The view names the toolchain, so the project pins one.
    let pin = pinned::channel();
    let deps = format!("beta = \"0.3\"\ndep = {{ path = \"../vendor/dep\" }}\n\n[toolchain]\nchannel = \"{pin}\"\n");
    let scratch = Scratch::new("resolved", &deps);
    scratch.write(
        "vendor/dep/Cargo.toml",
        "[package]\nname = \"dep\"\nversion = \"1.2.3\"\nedition = \"2021\"\n",
    );
    scratch.write("vendor/dep/src/lib.rs", "");
    let lock = scratch.sr("registry", &["lock"]);
    assert_eq!(lock.status.code(), Some(0), "{}", text(&lock.stderr));
    // With no engine state, the lock replays: the path package keeps its version and requirements.
    scratch.forget();
    let view = scratch.sr("none", &["query", "--view", "resolved", "--format", "json"]);
    assert_eq!(view.status.code(), Some(0), "{}", text(&view.stderr));
    let view = text(&view.stdout);
    let toolchain = text(&scratch.sr("none", &["query", "toolchain", "--format", "json"]).stdout);
    let origin = format!(r#"{{"type":"toolchain","origin":"local","name":"{pin}","#);
    assert!(toolchain.starts_with(&origin), "{toolchain}");
    let package = concat!(
        r#"{"type":"package","name":"app","dir":"","domain":"default","version":null,"publish":[],"edition":"2024","#,
        r#""rust-version":null,"license":null,"description":null,"repository":null,"#,
        r#""homepage":null,"documentation":null,"keywords":[],"categories":[],"readme":null,"license-file":null,"include":[],"exclude":[],"metadata":null,"#,
        r#""links":null,"default-run":null,"crates":[],"deps":[{"name":"beta","class":"normal","crate":null,"#,
        r#""target":{"external":{"name":"beta","version":"^0.3","source":{"registry":"crates-io"}}},"features":[],"#,
        r#""default-features":true,"optional":false,"public":false,"when":null,"cfg":[]},{"name":"dep","class":"normal","#,
        r#""crate":null,"target":{"external":{"name":"dep","version":null,"source":{"path":"../vendor/dep"}}},"#,
        r#""features":[],"default-features":true,"optional":false,"public":false,"when":null,"cfg":[]}],"features":[],"#,
        r#""feature-groups":[],"cfgs":[],"lints":[],"workspace-lints":true,"feature-policy":null,"test-feature-policy":null,"target-feature-policy":{},"replaced":[]}"#,
        "\n",
        r#"{"type":"package","name":"dep","dir":"../vendor/dep","domain":null,"version":"1.2.3","publish":null,"#,
        r#""edition":"2021","rust-version":null,"license":null,"description":null,"repository":null,"#,
        r#""homepage":null,"documentation":null,"keywords":[],"categories":[],"readme":null,"license-file":null,"include":[],"exclude":[],"metadata":null,"#,
        r#""links":null,"default-run":null,"crates":[{"name":"dep","kind":"lib","path":"src/lib.rs","edition":"2021","#,
        r#""discovered":true,"harness":false,"requires":[],"test":true,"doctest":true,"doc":true,"set":null}],"deps":[],"features":[],"feature-groups":[],"cfgs":[],"#,
        r#""lints":[],"workspace-lints":true,"feature-policy":null,"test-feature-policy":null,"target-feature-policy":{},"replaced":[]}"#,
        "\n",
    );
    let records = format!(
        concat!(
            r#"{{"type":"domain","name":"default","requirements":[]}}"#,
            "\n",
            r#"{{"type":"member","domain":"default","name":"app","deps":["beta 0.3","dep 1 (path ../vendor/dep)"],"#,
            r#""binds":[{{"record":"beta 0.3"}},{{"record":"dep 1 (path ../vendor/dep)"}}]}}"#,
            "\n",
            r#"{{"type":"record","domain":"default","id":"alpha 1","name":"alpha","version":"1.1.0","#,
            r#""source":{{"registry":"crates-io"}},"checksum":"sha256:{}","deps":[]}}"#,
            "\n",
            r#"{{"type":"record","domain":"default","id":"beta 0.3","name":"beta","version":"0.3.1","#,
            r#""source":{{"registry":"crates-io"}},"checksum":"sha256:{}","deps":["alpha 1"]}}"#,
            "\n",
            r#"{{"type":"record","domain":"default","id":"dep 1 (path ../vendor/dep)","name":"dep","version":"1.2.3","#,
            r#""source":{{"path":"../vendor/dep"}},"checksum":null,"deps":[],"binds":[]}}"#,
            "\n",
        ),
        checksum('2'),
        checksum('5'),
    );
    let body = format!("{toolchain}{package}{records}");
    // The real path of the root, with no `\\?\` before the drive on Windows.
    let root = fs::canonicalize(scratch.0.join("project"))
        .unwrap()
        .display()
        .to_string();
    let root = root.strip_prefix(r"\\?\").unwrap_or(&root);
    let header = format!(
        r#"{{"type":"view","schema":1,"view":"resolved","identity":"{}","root":{:?},"missing":["sources","compiler-facts"],"store":{:?}}}"#,
        subrosa::digest::B3::of(body.as_bytes()),
        root,
        scratch.0.join("store").display().to_string(),
    );
    assert_eq!(view, format!("{header}\n{body}"));
    // subrosa as `$CARGO` answers from these records. A dependency of crates.io names the index of crates.io as its source,
    // and has no `path` key, as Cargo gives it.
    scratch.write("op/facts", &view);
    let metadata = Command::new(crate::support::as_cargo())
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(root)
        .env("SUBROSA_CARGO_REPORT", scratch.0.join("op/0.cargo"))
        .output()
        .unwrap();
    let beta = concat!(
        r#""dependencies":[{"name":"beta","source":"registry+https://github.com/rust-lang/crates.io-index","#,
        r#""req":"^0.3","kind":null,"rename":null,"optional":false,"uses_default_features":true,"features":[],"#,
        r#""target":null,"registry":null},{"name":"dep","#,
    );
    assert!(text(&metadata.stdout).contains(beta), "{}", text(&metadata.stdout));

    let human = scratch.sr("none", &["query", "--view", "resolved"]);
    let human = text(&human.stdout);
    assert!(
        human.ends_with(
            "domain default\n  alpha 1.1.0  registry crates-io\n  beta 0.3.1  registry crates-io\n  dep 1.2.3  path ../vendor/dep\n"
        ),
        "{human}"
    );
    let scoped = scratch.sr("none", &["query", "--view", "resolved", "--field", "deps"]);
    assert_eq!(scoped.status.code(), Some(2));
    assert!(text(&scoped.stderr).starts_with("error[SR0004]: `--field` scopes the declared view only\n"));
}

/// Contract (SR6007): a lock that does not read stops the run, and subrosa writes nothing over it. The help
/// keeps each locked version: fix the text, or restore the file. For `subrosa.lock` a note says that a resolve with no lock
/// can move versions. For the `Cargo.lock` of an import, nothing says that subrosa writes it, which subrosa never does.
/// Catches advice to remove the lock, which drops each pin and each preference, and a run that writes over the lock.
/// Oracle: the SR6007 explanation in `src/cli/surface/codes.rs`, and the bytes of each lock, which do not change.
#[test]
fn a_lock_that_does_not_read_keeps_its_versions() {
    let scratch = Scratch::new("unreadable", "beta = \"0.3\"\n");
    let broken = locked("", false).replacen("version = \"1.1.0\"", "version = 1.1", 1);
    scratch.write("project/subrosa.lock", &broken);
    let lock = scratch.sr("registry", &["lock"]);
    let report = "error[SR6007]: `subrosa.lock` is not a valid lock: expected a string, found a float\n  --> subrosa.lock:14:11\n   \
                  |\n14 | version = 1.1\n   |           ^^^ here\n   |\n   = note: a resolve with no `subrosa.lock` chooses \
                  each version again, so versions can move\n   = help: fix the marked text, or restore `subrosa.lock` from \
                  version control\n\
                  Run `sr explain SR6007` for the explanation.\n";
    assert_eq!((lock.status.code(), text(&lock.stderr)), (Some(1), report.to_owned()));
    assert_eq!(scratch.read("project/subrosa.lock"), broken);
    for file in ["subrosa.toml", "subrosa.lock"] {
        fs::remove_file(scratch.0.join("project").join(file)).unwrap();
    }
    scratch.write(
        "project/Cargo.toml",
        "[package]\nname = \"app\"\nedition = \"2021\"\npublish = false\n",
    );
    scratch.write("project/src/lib.rs", "");
    let cargo_lock = "version = 9\n";
    scratch.write("project/Cargo.lock", cargo_lock);
    let import = scratch.sr("registry", &["import"]);
    let report = "error[SR6007]: `Cargo.lock` is not a valid lock: `Cargo.lock` format 9 is newer than the format 4 \
                  that subrosa reads\n --> Cargo.lock:1:11\n  |\n1 | version = 9\n  |           ^ here\n  |\n  = help: fix \
                  the marked text, or restore `Cargo.lock` from version control\n\
                  Run `sr explain SR6007` for the explanation.\n";
    assert_eq!(
        (import.status.code(), text(&import.stderr)),
        (Some(1), report.to_owned())
    );
    assert_eq!(scratch.read("project/Cargo.lock"), cargo_lock);
}

/// The verifier key of the logs of `tests/fixtures/log`, which `registry log` writes from the seed of 32 bytes of 1.
const LOG_KEY: &str = "example.com/log+9be5d3c6+AYqI4910CfGV/VLbLTy6XXLKZwm/HZQSG/N0iAG0D29c";

const FIRST_WITNESS: &str = "witness.example+3176bd45+BIE5dw6ofRdfVqNUZsNMfszLjYqRtO43ol32D1uPybOU";
const SECOND_WITNESS: &str = "witness.two+6c2d4a58+BO1JKMYo0cLG6ukDOJBZlWEpWSc6XGP5NjbBRhSshzfR";

/// A new lock entry needs the configured witness quorum, including after a weaker resolve warmed the store.
/// The independent Go fixture signs the exact checkpoint with two keys. One witness cannot vote twice.
#[test]
fn a_new_lock_entry_requires_the_configured_witnesses() {
    let scratch = Scratch::new("witness-quorum", "beta = \"0.3\"\n");
    let (url, origin, requests) = logged(&scratch, "base");
    let policy = format!("{origin} 2 {FIRST_WITNESS} {SECOND_WITNESS}");
    let run = |policy: &str, args: &[&str]| scratch.sr(&url, &[&["--set", policy], args].concat());
    let first = run(&origin, &["lock"]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    let previous = scratch.read("project/subrosa.lock");
    let checkpoint = include_str!("fixtures/log/base.cosigned");
    let (first_two, last) = checkpoint.trim_end().rsplit_once('\n').unwrap();
    let first_witness = first_two.lines().next_back().unwrap();
    for (note, reason) in [
        (
            format!("{first_two}\n"),
            "the checkpoint lacks the required witness cosignatures",
        ),
        (
            format!("{first_two}\n{first_witness}\n"),
            "a signer and key ID occur twice in a note",
        ),
        (
            format!("{first_two}\n{}\n", last.replacen("U/EB", "U/EA", 1)),
            "a witness cosignature does not verify",
        ),
    ] {
        scratch.write("registry/log/checkpoint", &note);
        let refused = run(&policy, &["update", "beta"]);
        let stderr = text(&refused.stderr);
        assert_eq!(refused.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("SR7006") && stderr.contains(reason), "{stderr}");
        assert_eq!(scratch.read("project/subrosa.lock"), previous);
    }
    scratch.write("registry/log/checkpoint", checkpoint);
    let accepted = run(&policy, &["update", "beta"]);
    assert_eq!(accepted.status.code(), Some(0), "{}", text(&accepted.stderr));
    assert_eq!(scratch.read("project/subrosa.lock"), previous);
    origin::taken(&requests);
    scratch.forget();
    fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap();
    let offline = run(&policy, &["lock", "--offline"]);
    assert_eq!(offline.status.code(), Some(0), "{}", text(&offline.stderr));
    assert_eq!(scratch.read("project/subrosa.lock"), previous);
    assert_eq!(origin::taken(&requests), Vec::<String>::new());
}

/// Local sparse fixture-registry origin with `tests/fixtures/log` log at `<origin>/log`. Gives origin URL, machine
/// `registries.crates-io.log` setting, and request log.
fn logged(scratch: &Scratch, log: &str) -> (String, String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let fixture = crate::support::scratch::root().join("tests/fixtures/log").join(log);
    for file in ["checkpoint", "al/ph/alpha", "be/ta/beta", "ga/mm/gamma"] {
        scratch.write(
            &format!("registry/log/{file}"),
            &fs::read_to_string(fixture.join(file)).unwrap(),
        );
    }
    let tiles = fixture.join("tile/0");
    for entry in fs::read_dir(&tiles).unwrap().flatten() {
        let partial = entry.path().join(
            fs::read_dir(entry.path())
                .unwrap()
                .flatten()
                .next()
                .unwrap()
                .file_name(),
        );
        let relative = partial
            .strip_prefix(&fixture)
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        let target = scratch.0.join("registry/log").join(&relative);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(&partial, target).unwrap();
    }
    let (url, requests) = sparse(scratch.0.join("registry"));
    let set = format!("registries.crates-io.log={url}/log {LOG_KEY}");
    (url, set, requests)
}

/// Contract: resolution reads package checksum lookups alongside index files. Proves versions entering
/// locks against signed checkpoints, once per store. The lock records the publisher of each version. A token publish
/// after a trusted publish of the package is held back with its reason, and an entry of `[policy.allow] publisher`
/// takes it. The trusted publish of a lock bounds only higher versions. A log that gives a locked version another
/// publisher is another history, so the proof of that version is SR7006. A replay and a `--locked` run make no request
/// of the log. Catches weaker publishers, repeated warm proofs, missing lock publishers, replay log reads, and
/// ineffective allow entries. Catches a locked version that its own record holds back, which hides the fork behind a
/// conflict. Oracle: `tests/fixtures/log/base.entries`, and `repub.entries`, which gives `beta 0.3.0` another
/// repository. Also the origin log, and hand-read lock grammar with `publisher`. `beta 0.3.1` is a token
/// publish after trusted `0.3.0`.
#[test]
fn a_checksum_log_proves_each_new_version_and_holds_back_a_weaker_publisher() {
    let scratch = Scratch::new("log", "beta = \"0.3\"\n");
    let (url, set, log) = logged(&scratch, "base");
    let requests = || origin::taken(&log);
    let fresh = |args: &[&str]| {
        fs::remove_file(scratch.0.join("project/subrosa.lock")).unwrap_or_default();
        fs::remove_dir_all(scratch.0.join("store/state")).unwrap_or_default();
        scratch.sr(&url, &[&["--set", &set], args].concat())
    };
    let alpha = "github fixture/alpha .github/workflows/publish.yml";
    let beta = "github fixture/beta .github/workflows/publish.yml";
    let lock = |beta_version: &str, beta_sum: char, beta_publisher: &str| {
        locked("", false)
            .replace(
                &format!("version = \"1.1.0\"\nsha256 = \"{}\"\n", checksum('2')),
                &format!(
                    "version = \"1.1.0\"\nsha256 = \"{}\"\npublisher = \"{alpha}\"\n",
                    checksum('2')
                ),
            )
            .replace(
                &format!("version = \"0.3.1\"\nsha256 = \"{}\"\n", checksum('5')),
                &format!(
                    "version = \"{beta_version}\"\nsha256 = \"{}\"\npublisher = \"{beta_publisher}\"\n",
                    checksum(beta_sum)
                ),
            )
    };
    let first = fresh(&["lock"]);
    let stdout = text(&first.stdout);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    assert_eq!(scratch.read("project/subrosa.lock"), lock("0.3.0", '4', beta));
    assert_eq!(
        stdout,
        format!(
            "subrosa.lock: added alpha 1 1.1.0\nsubrosa.lock: added beta 0.3 0.3.0 (newer `0.3.1` is a token publish after a \
             trusted publish: `0.3.0` came from `{beta}`)\n"
        )
    );
    assert_eq!(
        requests(),
        [
            "/al/ph/alpha 200",
            "/be/ta/beta 200",
            "/config.json 200",
            "/log/al/ph/alpha 200",
            "/log/be/ta/beta 200",
            "/log/checkpoint 200",
            "/log/tile/0/000.p/6 200",
        ]
    );
    // The store proved both versions, so a second resolve proves nothing.
    let again = fresh(&["lock"]);
    assert_eq!(again.status.code(), Some(0), "{}", text(&again.stderr));
    assert_eq!(scratch.read("project/subrosa.lock"), lock("0.3.0", '4', beta));
    assert_eq!(
        requests(),
        [
            "/al/ph/alpha? 304",
            "/be/ta/beta? 304",
            "/config.json 200",
            "/log/al/ph/alpha? 304",
            "/log/be/ta/beta? 304",
        ]
    );
    // Offline, the notes of the index files and of the lookups answer, and the marks of the store prove both versions.
    let offline = fresh(&["lock", "--offline"]);
    assert_eq!(offline.status.code(), Some(0), "{}", text(&offline.stderr));
    assert_eq!(scratch.read("project/subrosa.lock"), lock("0.3.0", '4', beta));
    assert_eq!(requests(), Vec::<String>::new());
    scratch.forget();
    let replay = scratch.sr(&url, &["--set", &set, "lock", "--locked"]);
    assert_eq!(replay.status.code(), Some(0), "{}", text(&replay.stderr));
    assert_eq!(requests(), Vec::<String>::new());
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\n\n\
         [[policy.allow.publisher]]\npackage = \"beta\"\nreason = \"the token publish is known\"\n",
    );
    // Offline, `beta 0.3.1` needs a proof that the store does not hold.
    let unproven = unwaited(&text(&fresh(&["lock", "--offline"]).stderr));
    let first = format!(
        "error[SR7007]: the store holds no proof from the checksum log `{url}/log` of each version below, and subrosa runs \
         offline\n  = note: `beta 0.3.1` enters the lock\n"
    );
    assert!(unproven.starts_with(&first), "{unproven}");
    assert_eq!(requests(), Vec::<String>::new());
    let allowed = fresh(&["lock"]);
    assert_eq!(allowed.status.code(), Some(0), "{}", text(&allowed.stderr));
    let lock_text = scratch.read("project/subrosa.lock");
    assert!(
        lock_text.contains(&format!(
            "version = \"0.3.1\"\nsha256 = \"{}\"\npublisher = \"token\"\n",
            checksum('5')
        )),
        "{lock_text}"
    );
    // A lookup that hides the trusted publish weakens no update: the lock holds it.
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\n",
    );
    let held = fresh(&["lock"]);
    assert_eq!(held.status.code(), Some(0), "{}", text(&held.stderr));
    let lookup = scratch.read("registry/log/be/ta/beta");
    scratch.write(
        "registry/log/be/ta/beta",
        lookup.lines().nth(1).map(|line| format!("{line}\n")).unwrap().as_str(),
    );
    scratch.forget();
    let hidden = scratch.sr(&url, &["--set", &set, "update", "beta"]);
    let stderr = text(&hidden.stderr);
    assert_eq!(hidden.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "`0.3.1` is a token publish after a trusted publish: the lock holds `0.3.0` from `{beta}`"
        )),
        "{stderr}"
    );
    // The log now gives `0.3.0` the publisher of another repository: another history of 6 entries, a fork. The trusted
    // publish of the lock bounds only higher versions, so `0.3.0` enters, and its proof finds the fork.
    let locked = scratch.read("project/subrosa.lock");
    let fixture = crate::support::scratch::root().join("tests/fixtures/log/repub");
    for file in [
        "checkpoint",
        "al/ph/alpha",
        "be/ta/beta",
        "ga/mm/gamma",
        "tile/0/000.p/6",
    ] {
        fs::copy(fixture.join(file), scratch.0.join("registry/log").join(file)).unwrap();
    }
    scratch.forget();
    let rewritten = scratch.sr(&url, &["--set", &set, "update", "beta"]);
    let stderr = unwaited(&text(&rewritten.stderr));
    let forked = format!(
        "error[SR7006]: the checksum log at `{url}/log` forked: its tree of 6 entries does not hold its tree of 6 entries\n"
    );
    assert_eq!(
        (rewritten.status.code(), stderr.starts_with(&forked)),
        (Some(1), true),
        "{stderr}"
    );
    assert_eq!(scratch.read("project/subrosa.lock"), locked);
}

/// Contract: versions absent from checksum logs are not candidates. Trusted publishes from other
/// repositories are withheld. Conflict explanations give each reason. The conflict offers the allow entry of the
/// publisher, which a solve proves. `sr update --precise` takes a version that the publisher filter
/// holds back. Index/log checksum mismatches cause SR6017 naming both sources. A mirror keeps the log of its registry,
/// so `sr fetch` from a mirror whose archive and index line agree is SR6017, with no archive request and no tree.
/// Newer log trees inconsistent with accepted stored trees cause SR7006. So do a checkpoint that its key does not
/// sign, a changed tile, and a lookup leaf past the tree. A log with no checkpoint is SR7004. Each failure keeps the
/// lock bytes. Catches versions without entries passing filters, repository changes retaining publisher identity, and
/// conflicts without filter fixes. Catches filtered pins, mismatches treated as missing entries or success, and
/// accepted forked checkpoints. Also catches a mirror read with no log, a proof that takes an unsigned checkpoint, a
/// changed tile, or a leaf past the tree, and a lock written after a failure. Oracle: `tests/fixtures/log/base.entries`
/// (`alpha 2.0.0` comes from `other/alpha`), `fork.entries` (another checksum at leaf 0), the C2SP rules of the
/// checksum log, and the fixture registry, by hand.
#[test]
fn a_checksum_log_refuses_an_unlogged_version_a_moved_repository_a_changed_checksum_and_a_fork() {
    let scratch = Scratch::new("log-refuses", "alpha = \"1\"\n");
    let (url, set, requests) = logged(&scratch, "base");
    let run = |args: &[&str]| {
        fs::remove_dir_all(scratch.0.join("store/state")).unwrap_or_default();
        scratch.sr(&url, &[&["--set", &set], args].concat())
    };
    scratch.write(
        "registry/al/ph/alpha",
        &(scratch.read("registry/al/ph/alpha") + ALPHA_1_2),
    );
    let unlogged = run(&["lock"]);
    assert_eq!(unlogged.status.code(), Some(0), "{}", text(&unlogged.stderr));
    assert_eq!(
        text(&unlogged.stdout),
        "subrosa.lock: added alpha 1 1.1.0 (newer `1.2.0` is not in the checksum log of its registry)\n"
    );
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nalpha = \"2\"\n",
    );
    let moved = run(&["lock"]);
    let stderr = text(&moved.stderr);
    assert_eq!(moved.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("error[SR6010]"), "{stderr}");
    assert!(
        stderr.contains(
            "(`2.0.0` is a trusted publish from another repository: `1.1.0` came from `github fixture/alpha \
             .github/workflows/publish.yml`)"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains(
            "help: exempt `alpha` from the publisher check with `{ package = \"alpha\", reason = \"…\" }` in \
             `[policy.allow] publisher`"
        ),
        "{stderr}"
    );
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\n",
    );
    let held = run(&["lock"]);
    assert_eq!(held.status.code(), Some(0), "{}", text(&held.stderr));
    let precise = run(&["update", "beta", "--precise", "0.3.1"]);
    assert_eq!(precise.status.code(), Some(0), "{}", text(&precise.stderr));
    assert_eq!(text(&precise.stdout), "subrosa.lock: moved beta 0.3 0.3.0 to 0.3.1\n");
    let index = scratch.read("registry/be/ta/beta");
    scratch.write("registry/be/ta/beta", &index.replace(&checksum('5'), &checksum('9')));
    let changed = run(&["update"]);
    let stderr = text(&changed.stderr);
    assert_eq!(changed.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[SR6017]: the checksum of version 0.3.1 differs between the index and the checksum log"),
        "{stderr}"
    );
    assert!(stderr.contains(&format!("gives sha256 {}", checksum('9'))), "{stderr}");
    assert!(
        stderr.contains(&format!("gives sha256 {} at leaf 5", checksum('5'))),
        "{stderr}"
    );
    scratch.write("registry/be/ta/beta", &index);
    // A mirror of the registry `corp` serves an archive and an index line that agree. The log of `corp` refuses the
    // line before the fetch. No archive request goes out, the store holds no tree, and the lock keeps its bytes.
    let archive = "altered archive";
    let altered = subrosa::digest::Sha256::of(archive.as_bytes())
        .hex()
        .digits(64)
        .to_owned();
    scratch.write("registry/dl/beta-0.3.1.crate", archive);
    scratch.write(
        "registry/mirror/config.json",
        &format!("{{\"dl\":\"{url}/dl/{{crate}}-{{version}}.crate\"}}"),
    );
    scratch.write("registry/mirror/al/ph/alpha", &scratch.read("registry/al/ph/alpha"));
    scratch.write("registry/mirror/be/ta/beta", &index.replace(&checksum('5'), &altered));
    scratch.write(
        "project/subrosa.toml",
        &format!(
            "[package]\nname = \"app\"\n\n[deps]\nbeta = {{ registry = \"corp\", version = \"0.3\" }}\n\n\
             [registries]\ncorp = {{ index = \"{url}/corp\" }}\n"
        ),
    );
    let (mirror, log) = (
        format!("registries.corp.mirror={url}/mirror"),
        format!("registries.corp.log={url}/log {LOG_KEY}"),
    );
    let locked = fs::read(scratch.0.join("project/subrosa.lock")).unwrap();
    origin::taken(&requests);
    let mirrored = run(&["fetch", "--set", &mirror, "--set", &log]);
    let stderr = unwaited(&text(&mirrored.stderr));
    let refused = "error[SR6017]: the checksum of version 0.3.1 differs between the index and the checksum log";
    assert!(stderr.starts_with(refused), "{stderr}");
    assert!(stderr.contains(&format!("gives sha256 {altered}")), "{stderr}");
    let requested = origin::taken(&requests);
    assert!(!requested.iter().any(|line| line.starts_with("/dl/")), "{requested:?}");
    assert!(!scratch.0.join("store/src-v1").exists());
    assert_eq!(fs::read(scratch.0.join("project/subrosa.lock")).unwrap(), locked);
    // The store took the checkpoint of 6 entries. A tree of 7 with another first entry is another history.
    let checkpoint = subrosa::digest::B3::of(format!("checkpoint {LOG_KEY}").as_bytes());
    let accepted = scratch.0.join("store/logs-v1").join(checkpoint.hex().digits(32));
    let before = fs::read(&accepted).unwrap();
    fs::remove_dir_all(scratch.0.join("registry/log")).unwrap();
    let (url, set, _requests) = logged(&scratch, "fork");
    scratch.write(
        "project/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nbeta = \"0.3\"\ngamma = \"1\"\n",
    );
    fs::remove_dir_all(scratch.0.join("store/state")).unwrap_or_default();
    let forked = scratch.sr(&url, &["--set", &set, "lock"]);
    let stderr = text(&forked.stderr);
    assert_eq!(forked.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[SR7006]: the checksum log at") && stderr.contains("forked"),
        "{stderr}"
    );
    assert_eq!(fs::read(&accepted).unwrap(), before);
    // `gamma 1.0.0` at leaf 3 enters the lock. A changed checkpoint, tile, or lookup fails its proof (SR7006). A log
    // that cannot answer is SR7004. The lock keeps its bytes.
    fs::remove_dir_all(scratch.0.join("registry/log")).unwrap();
    let (url, set, _requests) = logged(&scratch, "base");
    let log = |file: &str| fs::read(scratch.0.join("registry/log").join(file)).unwrap();
    let mut tile = log("tile/0/000.p/6");
    tile[0] ^= 1;
    let failed = |error: &str| format!("error[SR7006]: the checksum log at `{url}/log{error}");
    let address = url.trim_start_matches("http://");
    let cases = [
        (
            "ga/mm/gamma",
            Some(log("al/ph/alpha")),
            failed("` fails a check: the lookup for `gamma` names `alpha`"),
        ),
        (
            "checkpoint",
            Some(text(&log("checkpoint")).replace("\n6\n", "\n7\n").into_bytes()),
            failed("/checkpoint` fails a check: the signature of the key of the log does not verify"),
        ),
        (
            "tile/0/000.p/6",
            Some(tile),
            failed("` does not hold the entry that its lookup gives at leaf 3"),
        ),
        (
            "ga/mm/gamma",
            Some(text(&log("ga/mm/gamma")).replacen('3', "6", 1).into_bytes()),
            failed("` fails a check: a lookup names the leaf 6, past the tree of 6 entries"),
        ),
        (
            "checkpoint",
            None,
            format!("error[SR7004]: cannot fetch `{url}/log/checkpoint`: {address} answered 404"),
        ),
    ];
    let held = fs::read(scratch.0.join("project/subrosa.lock")).unwrap();
    for (file, changed, error) in cases {
        let path = scratch.0.join("registry/log").join(file);
        let bytes = fs::read(&path).unwrap();
        match changed {
            Some(changed) => fs::write(&path, changed).unwrap(),
            None => fs::remove_file(&path).unwrap(),
        }
        fs::remove_dir_all(scratch.0.join("store/state")).unwrap();
        let refused = scratch.sr(&url, &["--set", &set, "lock"]);
        let stderr = unwaited(&text(&refused.stderr));
        assert_eq!(
            (refused.status.code(), stderr.lines().next()),
            (Some(1), Some(error.as_str())),
            "{stderr}"
        );
        assert_eq!(fs::read(scratch.0.join("project/subrosa.lock")).unwrap(), held);
        fs::write(&path, bytes).unwrap();
    }
}

/// Contract (and Resolve): git dependencies lock branch revisions and
/// reached package directories. Includes subdirectory packages inheriting workspace versions and internal path
/// dependencies retaining the git source. A second resolve, after a new commit on the branch and a change of another
/// requirement, keeps the revision and starts no git process. Package `sr update` moves to the new commit. `sr update
/// --precise <revision>` restores the first, moving every package of that source. A `rev` of a full revision keeps
/// it: `--precise` with another revision is SR6010. Catches missing `revision` or `dir`, git path dependencies locked
/// as paths, and missing workspace inheritance. Catches per-run branch resolution and updates retaining revisions.
/// Catches `--precise` resolving branches instead of revisions or moving revision-pinned sources. A registry
/// dependency of a git package keeps its registry source. Oracle: the lock grammar of git sources by hand, `git
/// rev-parse` of the repository, and the spans of the category `process` of the trace.
#[test]
fn a_git_dependency_locks_its_revision_and_keeps_it() {
    let scratch = Scratch::new("git", "alpha = \"1\"\n");
    let up = scratch.0.join("up");
    scratch.write(
        "up/Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\nversion = \"0.3.0\"\n",
    );
    scratch.write(
        "up/crates/core/Cargo.toml",
        "[package]\nname = \"core-git\"\nversion.workspace = true\n\n[dependencies]\n\
         alpha = \"1\"\nfs-git = { path = \"../fs\" }\n",
    );
    scratch.write("up/crates/core/src/lib.rs", "");
    scratch.write(
        "up/crates/fs/Cargo.toml",
        "[package]\nname = \"fs-git\"\nversion = \"0.1.0\"\n",
    );
    scratch.write("up/crates/fs/src/lib.rs", "");
    git::run(&up, &["init", "-q"]);
    git::run(&up, &["add", "-A"]);
    git::run(&up, &["commit", "-q", "-m", "one"]);
    let first = git::run(&up, &["rev-parse", "HEAD"]);
    let url = git::file_url(&up);
    let manifest = |alpha: &str| {
        format!(
            "[package]\nname = \"app\"\n\n[deps]\nalpha = \"{alpha}\"\ncore-git = {{ git = \"{url}\", branch = \"main\" }}\n"
        )
    };
    scratch.write("project/subrosa.toml", &manifest("1"));
    let output = scratch.sr("registry", &["lock"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let lock = scratch.read("project/subrosa.lock");
    let source = format!("git {url} branch main");
    assert!(
        lock.contains(&format!(
            "[package.\"alpha 1\"]\nversion = \"1.1.0\"\nsha256 = \"{}\"\n",
            checksum('2')
        )),
        "{lock}"
    );
    let record = |name: &str, version: &str, revision: &str, dir: &str| {
        format!(
            "[package.\"{name} ({source})\"]\nversion = \"{version}\"\nrevision = \"sha1:{revision}\"\ndir = \"{dir}\"\n"
        )
    };
    assert!(
        lock.contains(&record("core-git 0.3", "0.3.0", &first, "crates/core")),
        "{lock}"
    );
    assert!(
        lock.contains(&record("fs-git 0.1", "0.1.0", &first, "crates/fs")),
        "{lock}"
    );
    scratch.write("up/crates/fs/src/lib.rs", "pub fn two() {}\n");
    git::run(&up, &["commit", "-q", "-am", "two"]);
    let second = git::run(&up, &["rev-parse", "HEAD"]);
    scratch.write("project/subrosa.toml", &manifest("1.0"));
    scratch.forget();
    let trace = scratch.0.join("trace.json");
    let output = scratch.sr("registry", &["--trace", trace.to_str().unwrap(), "lock"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let kept = scratch.read("project/subrosa.lock");
    assert!(
        kept.contains(&record("fs-git 0.1", "0.1.0", &first, "crates/fs")),
        "{kept}"
    );
    assert_eq!(
        git::processes(&fs::read_to_string(&trace).unwrap()),
        0,
        "the locked revision needs no git"
    );
    let output = scratch.sr("registry", &["update", "core-git"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let moved = scratch.read("project/subrosa.lock");
    assert!(
        moved.contains(&record("fs-git 0.1", "0.1.0", &second, "crates/fs")),
        "{moved}"
    );
    // `--precise` gives the source of the package a revision, and each package of the source moves with it.
    let output = scratch.sr("registry", &["update", "core-git", "--precise", &first]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let back = scratch.read("project/subrosa.lock");
    assert!(
        back.contains(&record("fs-git 0.1", "0.1.0", &first, "crates/fs")),
        "{back}"
    );
    // A `rev` of a full revision names the revision of its source, so no update moves it.
    let pinned = manifest("1.0").replace("branch = \"main\"", &format!("rev = \"{second}\""));
    scratch.write("project/subrosa.toml", &pinned);
    let output = scratch.sr("registry", &["lock"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let output = scratch.sr("registry", &["update", "core-git", "--precise", &first]);
    let error =
        format!("error[SR6010]: the requirements of `subrosa.lock` take no `core-git` at the revision `{first}`\n");
    let stderr = text(&output.stderr);
    let first = stderr
        .lines()
        .find(|line| line.starts_with("error["))
        .map(|line| format!("{line}\n"));
    assert_eq!((output.status.code(), first), (Some(1), Some(error)), "{stderr}");
}

/// Contract: import maps reference-free git `[patch.crates-io]` entries to root
/// patches with `branch = "HEAD"`. Expands short `rev` from `Cargo.lock`. Reports SR3004 for each. Cargo lock
/// translation retains git records and revisions even after default-branch moves. No git record moves during import.
/// Without `Cargo.lock`, import resolves short `rev` once. Non-GitHub origins require fetching all branches and tags.
/// With `Cargo.lock` and the trees in the store, an import runs offline. A warm plan takes its units of git packages
/// from the state file. A plan acquires each tree that the store lacks, so offline it names each one (SR7007).
/// Catches git patches remaining SR3003 and unexpanded short revisions causing SR1003 at locking. Catches short/full
/// revision comparisons causing SR3005. Catches dropped git records causing default-branch re-resolution and moves.
/// Catches unresolved short revisions without `Cargo.lock`. Catches short revisions that the git records of
/// `Cargo.lock` give resolved again, git units whose state encoding does not decode, and a lacked tree left unnamed.
/// Two short revisions of one URL each resolve, and a git record that `Cargo.lock` lacks is an addition of the lock.
/// Catches a second short revision of a URL left unresolved, and a lacked git record taken as held. The `version` of a
/// git patch stays in the native patch and in the export, because Cargo checks it against the package at the reference.
/// A fresh export must read each acquired Git manifest even if the store lacked it at the start.
/// Catches a version that the import or the export drops. Oracle: `git rev-parse` of each repository, the lock grammar
/// of git sources by hand, the form of a git source of Cargo 3960fa69b (`SourceId::as_url`), and the patch table of the
/// Cargo book. The trace names each query that runs.
#[test]
fn an_import_keeps_the_git_revisions_of_cargo_lock() {
    let scratch = Scratch::new("import-git", "");
    fs::remove_file(scratch.0.join("project/subrosa.toml")).unwrap();
    let repository = |dir: &str, manifest: &str| {
        let path = scratch.0.join(dir);
        scratch.write(&format!("{dir}/Cargo.toml"), manifest);
        scratch.write(&format!("{dir}/src/lib.rs"), "");
        git::run(&path, &["init", "-q"]);
        git::run(&path, &["add", "-A"]);
        git::run(&path, &["commit", "-q", "-m", "one"]);
        (git::file_url(&path), git::run(&path, &["rev-parse", "HEAD"]))
    };
    let (up, first) = repository("up", "[package]\nname = \"alpha\"\nversion = \"1.0.0\"\n");
    let (side, revision) = repository("side", "[package]\nname = \"side-git\"\nversion = \"0.1.0\"\n");
    git::run(&scratch.0.join("up"), &["commit", "-q", "--allow-empty", "-m", "two"]);
    let short = revision.get(..7).unwrap();
    let team = format!(
        "[package]\nname = \"app\"\nedition = \"2021\"\npublish = false\n\n[dependencies]\nalpha = \"1\"\n\
         side-git = {{ git = \"{side}\", rev = \"{short}\" }}\n\n[patch.crates-io]\nalpha = {{ version = \"1\", git = \"{up}\" }}\n"
    );
    let locked = format!(
        "version = 4\n\n[[package]]\nname = \"alpha\"\nversion = \"1.0.0\"\nsource = \"git+{up}#{first}\"\n\n\
         [[package]]\nname = \"app\"\nversion = \"0.0.0\"\ndependencies = [\n \"alpha\",\n \"side-git\",\n]\n\n\
         [[package]]\nname = \"side-git\"\nversion = \"0.1.0\"\nsource = \"git+{side}?rev={short}#{revision}\"\n"
    );
    scratch.write("project/Cargo.toml", &team);
    scratch.write("project/src/lib.rs", "");
    scratch.write("project/Cargo.lock", &locked);
    let output = scratch.sr("registry", &["import"]);
    let stderr = text(&output.stderr);
    assert_eq!(
        (output.status.code(), text(&output.stdout)),
        (Some(0), "wrote subrosa.toml\nwrote subrosa.lock\n".to_owned()),
        "{stderr}"
    );
    for line in [
        "warning[SR3004]: Cargo.toml: git patch `alpha` is not imported as written\n".to_owned(),
        format!(
            "warning[SR3004]: Cargo.toml: `rev = \"{short}\"` of git dependency `side-git` is not imported as written\n"
        ),
    ] {
        assert!(stderr.contains(&line), "{line}\n{stderr}");
    }
    let manifest = scratch.read("project/subrosa.toml");
    for entry in [
        format!("side-git = {{ git = \"{side}\", rev = \"{revision}\" }}\n"),
        format!(
            "[patch]\nalpha = {{ version = \"1\", git = \"{up}\", branch = \"HEAD\", from = \"crates-io\", domain = \"default\" }}\n"
        ),
    ] {
        assert!(manifest.contains(&entry), "{entry}\n{manifest}");
    }
    // The export keeps the version of the git patch, which Cargo checks against the package at the reference, and
    // names the default branch by no key, as the manifest of Cargo does.
    fs::remove_file(scratch.0.join("project/Cargo.toml")).unwrap();
    let fresh = format!("store={}", scratch.0.join("export-store").display());
    let output = scratch.sr("registry", &["--set", &fresh, "export"]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let export = scratch.read("project/Cargo.toml");
    let patch = format!("[patch.crates-io]\nalpha = {{ version = \"^1\", git = \"{up}\" }}\n");
    assert!(export.contains(&patch), "{patch}\n{export}");
    let lock = scratch.read("project/subrosa.lock");
    for record in [
        format!("[package.\"alpha 1 (git {up} branch HEAD)\"]\nversion = \"1.0.0\"\nrevision = \"sha1:{first}\"\n"),
        format!(
            "[package.\"side-git 0.1 (git {side} rev {revision})\"]\nversion = \"0.1.0\"\nrevision = \"sha1:{revision}\"\n"
        ),
    ] {
        assert!(lock.contains(&record), "{record}\n{lock}");
    }
    // With `Cargo.lock`, the import takes each full revision from there, so it runs offline and writes the same files.
    // The import wrote the export over the Cargo files, so each next import takes the files of the team again.
    let written = (scratch.read("project/subrosa.toml"), lock);
    for file in ["subrosa.toml", "subrosa.lock"] {
        fs::remove_file(scratch.0.join("project").join(file)).unwrap();
    }
    scratch.write("project/Cargo.toml", &team);
    scratch.write("project/Cargo.lock", &locked);
    let output = scratch.sr("registry", &["--offline", "import"]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(
        (
            scratch.read("project/subrosa.toml"),
            scratch.read("project/subrosa.lock")
        ),
        written
    );
    // A cold plan runs the query of the plan, and a warm plan takes it from the state file. The project names no
    // channel, so the pinned toolchain serves `stable`.
    let stable = format!("toolchains.stable={}", pinned::sysroot());
    let plans = |name: &str| {
        let trace = scratch.0.join(name);
        let traced = ["--trace", trace.to_str().unwrap()];
        let output = scratch.sr(
            "registry",
            &[&["--set", &stable, "--offline"], &traced[..], &["build", "--plan"]].concat(),
        );
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        let spans = fs::read_to_string(&trace).unwrap();
        spans.matches(r#""name":"Plan","cat":"query""#).count()
    };
    assert_eq!((plans("cold.json"), plans("warm.json")), (1, 0));
    // Offline, a plan names each tree that the store lacks.
    for hex in [&first, &revision] {
        fs::remove_dir_all(
            scratch
                .0
                .join("store/src-v1")
                .join(format!("git-{}", hex.get(..32).unwrap())),
        )
        .unwrap();
    }
    let output = scratch.sr("registry", &["--set", &stable, "--offline", "build", "--plan"]);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    for (url, hex) in [(&up, &first), (&side, &revision)] {
        let line = format!(
            "error[SR7007]: the git source `{url}` at the revision `{hex}` is not in the store, and subrosa runs offline\n"
        );
        assert!(stderr.contains(&line), "{line}\n{stderr}");
    }
    // Without `Cargo.lock`, resolution expands short `rev` by fetching all branches and tags from an origin without
    // an API. Uses a fresh store with no cached commits.
    for file in ["subrosa.toml", "subrosa.lock", "Cargo.lock"] {
        fs::remove_file(scratch.0.join("project").join(file)).unwrap();
    }
    scratch.write("project/Cargo.toml", &team);
    let store = format!("store={}", scratch.0.join("store-fresh").display());
    // With no lock, the registry offers 1.1.0. A Git overlay at 1.0.0 loses until the edge excludes 1.1.0.
    let unused = scratch.sr("registry", &["--set", &store, "import"]);
    assert_eq!(unused.status.code(), Some(1));
    assert!(text(&unused.stderr).contains("SR6013"), "{}", text(&unused.stderr));
    assert!(!scratch.0.join("project/subrosa.toml").exists());
    scratch.write(
        "project/Cargo.toml",
        &team.replace("alpha = \"1\"", "alpha = \"=1.0.0\""),
    );
    let output = scratch.sr("registry", &["--set", &store, "import"]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let manifest = scratch.read("project/subrosa.toml");
    let entry = format!("side-git = {{ git = \"{side}\", rev = \"{revision}\" }}\n");
    assert!(manifest.contains(&entry), "{entry}\n{manifest}");
    // Two short revisions of one URL each resolve: a workspace of two packages, each at a commit of its own. A
    // `Cargo.lock` that holds neither record names each as an addition.
    let path = scratch.0.join("pair");
    scratch.write("pair/Cargo.toml", "[workspace]\nmembers = [\"one\", \"two\"]\n");
    for (member, package) in [("one", "pair-one"), ("two", "pair-two")] {
        scratch.write(
            &format!("pair/{member}/Cargo.toml"),
            &format!("[package]\nname = \"{package}\"\nversion = \"0.1.0\"\n"),
        );
        scratch.write(&format!("pair/{member}/src/lib.rs"), "");
    }
    git::run(&path, &["init", "-q"]);
    git::run(&path, &["add", "-A"]);
    git::run(&path, &["commit", "-q", "-m", "one"]);
    let one = git::run(&path, &["rev-parse", "HEAD"]);
    git::run(&path, &["commit", "-q", "--allow-empty", "-m", "two"]);
    let (pair, two) = (git::file_url(&path), git::run(&path, &["rev-parse", "HEAD"]));
    let deps = format!(
        "pair-one = {{ git = \"{pair}\", rev = \"{}\" }}\npair-two = {{ git = \"{pair}\", rev = \"{}\" }}\n",
        one.get(..7).unwrap(),
        two.get(..7).unwrap()
    );
    scratch.write(
        "project/Cargo.toml",
        &format!(
            "[package]\nname = \"app\"\nedition = \"2021\"\npublish = false\n\n[dependencies]\nalpha = \"1\"\n{deps}\n\
             [patch.crates-io]\nalpha = {{ git = \"{up}\" }}\n"
        ),
    );
    scratch.write(
        "project/Cargo.lock",
        &format!(
            "version = 4\n\n[[package]]\nname = \"alpha\"\nversion = \"1.0.0\"\nsource = \"git+{up}#{first}\"\n\n\
             [[package]]\nname = \"app\"\nversion = \"0.0.0\"\ndependencies = [\n \"alpha\",\n]\n"
        ),
    );
    for file in ["subrosa.toml", "subrosa.lock"] {
        fs::remove_file(scratch.0.join("project").join(file)).unwrap();
    }
    let output = scratch.sr("registry", &["--set", &store, "import"]);
    let added = [("pair-one", &one), ("pair-two", &two)]
        .map(|(package, hex)| format!("subrosa.lock: added {package} 0.1 (git {pair} rev {hex}) 0.1.0\n"));
    assert_eq!(
        (output.status.code(), text(&output.stdout)),
        (
            Some(0),
            format!("wrote subrosa.toml\nwrote subrosa.lock\n{}", added.concat())
        ),
        "{}",
        text(&output.stderr)
    );
    let manifest = scratch.read("project/subrosa.toml");
    for (package, hex) in [("pair-one", &one), ("pair-two", &two)] {
        let entry = format!("{package} = {{ git = \"{pair}\", rev = \"{hex}\" }}\n");
        assert!(manifest.contains(&entry), "{entry}\n{manifest}");
    }
}

/// Contract: git-tree packages inherit from their tree's workspace. Shared path dependencies start at that workspace
/// directory and retain the tree's git source. Packages without tree workspaces never search above the tree top. Even a
/// stored ancestor `Cargo.toml` with `[workspace]` cannot satisfy inheritance: SR1017. A package that inherits nothing
/// reads no manifest above it, so a top manifest that does not parse is no error. Catches shared paths rooted in the
/// store (SR1003). Also catches workspace searches escaping tree roots, and searches for a package that inherits
/// nothing. Oracle: the lock grammar of git sources by hand, and `find_root` of Cargo 3960fa69b, bounded by the tree.
/// Cargo skips a git manifest that does not parse, and reads a workspace only for a package that inherits.
#[test]
fn a_git_package_lowers_within_the_top_of_its_tree() {
    let scratch = Scratch::new("git-bound", "");
    let repository = |dir: &str, files: &[(&str, &str)]| {
        for (file, text) in files {
            scratch.write(&format!("{dir}/{file}"), text);
        }
        let path = scratch.0.join(dir);
        git::run(&path, &["init", "-q"]);
        git::run(&path, &["add", "-A"]);
        git::run(&path, &["commit", "-q", "-m", "one"]);
        (git::file_url(&path), git::run(&path, &["rev-parse", "HEAD"]))
    };
    let (up, revision) = repository(
        "up",
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\nversion = \"0.3.0\"\n\n\
                 [workspace.dependencies]\nfs-git = { path = \"crates/fs\" }\n",
            ),
            (
                "crates/core/Cargo.toml",
                "[package]\nname = \"core-git\"\nversion.workspace = true\n\n[dependencies]\nfs-git.workspace = true\n",
            ),
            (
                "crates/fs/Cargo.toml",
                "[package]\nname = \"fs-git\"\nversion = \"0.1.0\"\n",
            ),
        ],
    );
    let (lone, top) = repository(
        "lone",
        &[(
            "Cargo.toml",
            "[package]\nname = \"lone-git\"\nversion.workspace = true\n",
        )],
    );
    scratch.write(
        "store/src-v1/Cargo.toml",
        "[workspace]\n\n[workspace.package]\nversion = \"9.9.9\"\n",
    );
    let manifest = |deps: &str| format!("[package]\nname = \"app\"\n\n[deps]\n{deps}");
    scratch.write(
        "project/subrosa.toml",
        &manifest(&format!("core-git = {{ git = \"{up}\", branch = \"main\" }}\n")),
    );
    let output = scratch.sr("registry", &["lock"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let lock = scratch.read("project/subrosa.lock");
    let record = format!(
        "[package.\"fs-git 0.1 (git {up} branch main)\"]\nversion = \"0.1.0\"\nrevision = \"sha1:{revision}\"\n\
         dir = \"crates/fs\"\n"
    );
    assert!(lock.contains(&record), "{record}\n{lock}");
    scratch.write(
        "project/subrosa.toml",
        &manifest(&format!("lone-git = {{ git = \"{lone}\", branch = \"main\" }}\n")),
    );
    let output = scratch.sr("registry", &["lock"]);
    let stderr = text(&output.stderr);
    let error = format!(
        "error[SR1017]: `src-v1/git-{}/Cargo.toml` inherits `version`, but it has no workspace",
        top.get(..32).unwrap()
    );
    assert_eq!(
        (
            output.status.code(),
            stderr.lines().find(|line| line.starts_with("error["))
        ),
        (Some(1), Some(error.as_str())),
        "{stderr}"
    );
    let (bare, first) = repository(
        "bare",
        &[
            ("Cargo.toml", "["),
            (
                "crates/one/Cargo.toml",
                "[package]\nname = \"one-git\"\nversion = \"0.1.0\"\n",
            ),
        ],
    );
    scratch.write(
        "project/subrosa.toml",
        &manifest(&format!("one-git = {{ git = \"{bare}\", branch = \"main\" }}\n")),
    );
    let output = scratch.sr("registry", &["lock"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let lock = scratch.read("project/subrosa.lock");
    let record = format!(
        "[package.\"one-git 0.1 (git {bare} branch main)\"]\nversion = \"0.1.0\"\nrevision = \"sha1:{first}\"\n\
         dir = \"crates/one\"\n"
    );
    assert!(lock.contains(&record), "{record}\n{lock}");
}

/// Contract: the solution `msrv <bound>` resolves the requirements that users build of each member that
/// the bound reaches: each member that states it, and each member that one of them reaches through a member edge, a
/// build edge, a root `[patch]` that gives a package to a member, or an optional edge, also in another domain. A test
/// edge and an entry of a test crate reach nothing. `[bindings."msrv <bound>"]` gives each reached member the records
/// that its requirements bind there, with an exact empty list too. A promise that does not hold keeps its members with
/// no binding, so the lock replays with no index. The members that a bound reaches are an input: a lock with no
/// bindings, and a removed member edge that changes no requirement, are SR6008 under `--locked`, and `sr lock` binds
/// them again. Catches requirements of test-only members and test crates in a promise (`alpha 2` needs rustc 1.90),
/// members of another member's edge left out, a stale reach that replays, and a failed promise that resolves on each
/// run. Oracle: the fixture, traced by hand.
#[test]
fn an_msrv_solution_binds_each_member_that_its_bound_reaches() {
    let scratch = Scratch::new("msrv-reach", "");
    let line = |version: &str, digit: char, rust: &str| {
        format!(
            "{{\"name\":\"alpha\",\"vers\":\"{version}\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\"yanked\":false,\"rust_version\":\"{rust}\",\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            checksum(digit)
        )
    };
    let alpha = [
        line("1.0.0", '1', "1.70"),
        line("1.1.0", '2', "1.75"),
        line("2.0.0", '3', "1.90"),
    ];
    scratch.write("registry/al/ph/alpha", &alpha.concat());
    let members = "[\"app\", \"base\", \"gamma\", \"gen\", \"probe\", \"solo\"]";
    scratch.write(
        "project/subrosa.toml",
        &format!("[workspace]\nmembers = {members}\n\n[patch]\ngamma = {{ path = \"gamma\" }}\n"),
    );
    let app = "[package]\nname = \"app\"\nrust-version = \"1.80\"\n\n[deps]\nbase = true\n\
               gamma = { version = \"1\", registry = \"crates-io\" }\nbeta = { version = \"0.3\", optional = true }\n\n\
               [build-deps]\ngen = true\n\n[test-deps]\nprobe = true\n\n\
               [features]\nextra = [\"dep:beta\"]\n\n[crates.it]\nkind = \"test\"\npath = \"tests/it.rs\"\n\n\
               [crates.it.deps]\nalpha = \"2\"\n";
    scratch.write("project/app/subrosa.toml", app);
    scratch.write("project/app/tests/it.rs", "");
    for (name, more) in [
        ("base", ""),
        ("gamma", "version = \"1.0.0\"\n"),
        ("gen", ""),
        ("probe", ""),
        ("solo", "rust-version = \"1.70\"\n"),
    ] {
        let wanted = if name == "probe" { "2" } else { "1" };
        let manifest = format!("[package]\nname = \"{name}\"\n{more}\n[deps]\nalpha = \"{wanted}\"\n");
        scratch.write(&format!("project/{name}/subrosa.toml"), &manifest);
    }
    let lock = |args: &[&str]| {
        let output = scratch.sr("registry", args);
        (output.status.code(), text(&output.stderr))
    };
    assert_eq!(lock(&["lock"]).0, Some(0));
    let tail = |lock: &str| lock.get(lock.find("\n[solution.").unwrap()..).unwrap().to_owned();
    let solved = format!(
        "\n[solution.\"msrv 1.70.0\"]\n\n[solution.\"msrv 1.70.0\".\"alpha 1\"]\nversion = \"1.0.0\"\nsha256 = \"{}\"\n\n\
         [solution.\"msrv 1.80.0\"]\n\n\
         [bindings.\"msrv 1.70.0\"]\nsolo = [\n \"alpha 1\",\n]\n\n\
         [bindings.\"msrv 1.80.0\"]\napp = [\n \"beta\",\n]\nbase = [\n \"alpha 1\",\n]\ngamma = [\n \"alpha 1\",\n]\n\
         gen = [\n \"alpha 1\",\n]\n",
        checksum('1')
    );
    let written = scratch.read("project/subrosa.lock");
    assert_eq!(tail(&written), solved);

    // A lock with no bindings is older: `--locked` names what it lacks, and `sr lock` binds it again.
    let older = written.get(..=written.find("\n[bindings.").unwrap()).unwrap();
    scratch.write("project/subrosa.lock", older);
    let (code, stderr) = lock(&["lock", "--locked"]);
    let reach = "  = note: changed: the members that a `rust-version` reaches:";
    assert_eq!(
        (code, stderr.lines().filter(|line| line.starts_with(reach)).count()),
        (Some(1), 5),
        "{stderr}"
    );
    assert_eq!(lock(&["lock"]).0, Some(0));
    assert_eq!(scratch.read("project/subrosa.lock"), written);

    // A member edge is no requirement, so only the reach of the bound changes.
    scratch.write("project/app/subrosa.toml", &app.replace("base = true\n", ""));
    let (code, stderr) = lock(&["lock", "--locked"]);
    let note = format!("{reach} no longer msrv 1.80.0 base");
    assert_eq!(
        (code, stderr.lines().any(|line| line == note)),
        (Some(1), true),
        "{stderr}"
    );
    assert_eq!(lock(&["lock"]).0, Some(0));
    let without = solved.replace("base = [\n \"alpha 1\",\n]\n", "");
    assert_eq!(tail(&scratch.read("project/subrosa.lock")), without);

    // A promise that does not hold keeps its members with no binding, and the lock replays with no index.
    scratch.write(
        "project/solo/subrosa.toml",
        "[package]\nname = \"solo\"\nrust-version = \"1.60\"\n\n[deps]\nalpha = \"1\"\n",
    );
    let (code, stderr) = lock(&["lock"]);
    assert_eq!((code, stderr.contains("warning[SR6014]")), (Some(0), true), "{stderr}");
    let broken = "\n[solution.\"msrv 1.80.0\"]\n\n[bindings.\"msrv 1.60.0\"]\nsolo = []\n\n\
                  [bindings.\"msrv 1.80.0\"]\napp = [\n \"beta\",\n]\ngamma = [\n \"alpha 1\",\n]\ngen = [\n \"alpha 1\",\n]\n";
    assert_eq!(tail(&scratch.read("project/subrosa.lock")), broken);
    scratch.forget();
    let replay = scratch.sr("absent", &["lock"]);
    assert_eq!(
        (
            replay.status.code(),
            text(&replay.stdout),
            text(&replay.stderr).contains("SR6014")
        ),
        (Some(0), String::new(), false),
        "{}",
        text(&replay.stderr)
    );

    // A member of another domain that the bound reaches takes the solution and its bindings in its own lock.
    scratch.write(
        "project/subrosa.toml",
        "[workspace]\nmembers = [\"app\", \"tool\"]\n\n[domains.tools]\nmembers = [\"tool\"]\n",
    );
    scratch.write(
        "project/app/subrosa.toml",
        "[package]\nname = \"app\"\nrust-version = \"1.80\"\n\n[deps]\ntool = true\n",
    );
    scratch.write(
        "project/tool/subrosa.toml",
        "[package]\nname = \"tool\"\n\n[deps]\nalpha = \"1\"\n",
    );
    assert_eq!(lock(&["lock"]).0, Some(0));
    let own = "\n[solution.\"msrv 1.80.0\"]\n\n[bindings.\"msrv 1.80.0\"]\napp = []\n";
    assert_eq!(tail(&scratch.read("project/subrosa.lock")), own);
    let other = "\n[solution.\"msrv 1.80.0\"]\n\n[bindings.\"msrv 1.80.0\"]\ntool = [\n \"alpha\",\n]\n";
    assert_eq!(tail(&scratch.read("project/subrosa.tools.lock")), other);
}

/// Contract: a package outside the workspace can depend on a member that a root `[patch]` gives. That
/// member joins a bound only when the solve of the bound binds such a package, and the bound solves again with the
/// requirements of the member. `delta` names `gamma`, so `gamma` joins the bound 1.75 of `mid`, and so does `tool` of
/// the domain `tools`, which `gamma` reaches: its lock solves and binds it. No package of the bound 1.70 of `solo` names
/// `gamma`, so the requirement `alpha ^1.1` of `gamma`, which needs rustc 1.75, stays out of that promise. Each lock
/// that holds a joined member replays. The `[patch]` of `gamma` is not stale in `tools`, because it names a member.
/// Catches a patched member that a package outside binds left out of the solve, a member of another domain that a
/// joined member reaches left out, a patch to a member of another domain that fails as stale (SR6013), a patched member
/// that breaks a promise that never reaches it, and a joined member that resolves on each run. Oracle: the fixture,
/// traced by hand.
#[test]
fn a_patched_member_joins_the_bound_of_a_package_that_names_it() {
    let scratch = Scratch::new("msrv-joins", "");
    let line = |(name, version): (&str, &str), deps: &str, digit: char, rust: &str| {
        format!(
            "{{\"name\":\"{name}\",\"vers\":\"{version}\",\"deps\":[{deps}],\"cksum\":\"{}\",\"features\":{{}},\
             \"yanked\":false,\"rust_version\":\"{rust}\",\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            checksum(digit)
        )
    };
    let gamma = r#"{"name":"gamma","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}"#;
    let alpha = line(("alpha", "1.0.0"), "", '1', "1.70") + &line(("alpha", "1.1.0"), "", '2', "1.75");
    scratch.write("registry/al/ph/alpha", &alpha);
    scratch.write("registry/de/lt/delta", &line(("delta", "1.0.0"), gamma, '7', "1.60"));
    scratch.write(
        "project/subrosa.toml",
        "[workspace]\nmembers = [\"gamma\", \"mid\", \"solo\", \"tool\"]\n\n[domains.tools]\nmembers = [\"tool\"]\n\n\
         [patch]\ngamma = { path = \"gamma\" }\n",
    );
    for (name, more, deps) in [
        ("gamma", "version = \"1.0.0\"\n", "alpha = \"1.1\"\ntool = true\n"),
        ("tool", "", "alpha = \"1.1\"\n"),
        ("mid", "rust-version = \"1.75\"\n", "delta = \"1\"\n"),
        ("solo", "rust-version = \"1.70\"\n", "alpha = \"1\"\n"),
    ] {
        let manifest = format!("[package]\nname = \"{name}\"\n{more}\n[deps]\n{deps}");
        scratch.write(&format!("project/{name}/subrosa.toml"), &manifest);
    }
    let locked = scratch.sr("registry", &["lock"]);
    assert_eq!(
        (locked.status.code(), text(&locked.stderr).contains("SR6014")),
        (Some(0), false),
        "{}",
        text(&locked.stderr)
    );
    let lock = scratch.read("project/subrosa.lock");
    let tail = format!(
        "\n[solution.\"msrv 1.70.0\"]\n\n[solution.\"msrv 1.70.0\".\"alpha 1\"]\nversion = \"1.0.0\"\nsha256 = \"{}\"\n\n\
         [solution.\"msrv 1.75.0\"]\n\n[bindings.\"msrv 1.70.0\"]\nsolo = [\n \"alpha\",\n]\n\n\
         [bindings.\"msrv 1.75.0\"]\ngamma = [\n \"alpha\",\n]\nmid = [\n \"delta\",\n]\n",
        checksum('1')
    );
    assert!(lock.ends_with(&tail), "{lock}");
    let tools = scratch.read("project/subrosa.tools.lock");
    let joined = "\n[solution.\"msrv 1.75.0\"]\n\n[bindings.\"msrv 1.75.0\"]\ntool = [\n \"alpha\",\n]\n";
    assert!(tools.ends_with(joined), "{tools}");
    let replay = scratch.sr("absent", &["lock", "--locked"]);
    assert_eq!(
        (replay.status.code(), text(&replay.stdout)),
        (Some(0), String::new()),
        "{}",
        text(&replay.stderr)
    );
}

/// A fresh fetch includes each tool-only Git revision. A failed last link must leave every shared name unpublished.
/// The selected binary survives the loss of both origins and the original store.
#[test]
fn git_tools_prepare_offline_and_publish_as_a_set() {
    let scratch = Scratch::new("git-tools", "");
    scratch.write("project/src/lib.rs", "");
    scratch.write(
        "project/subrosa.toml",
        &format!("[package]\nname='app'\n[toolchain]\nchannel='{}'\n", pinned::channel()),
    );
    let run = |args: &[&str]| {
        let result = scratch.sr("registry", args);
        assert_eq!(result.status.code(), Some(0), "{}", text(&result.stderr));
        text(&result.stdout)
    };
    for (name, source) in [
        ("gprobe", "fn main() { println!(\"selected\"); }"),
        ("zbad", "compile_error!(\"last tool failed\"); fn main() {}"),
    ] {
        let dir = scratch.0.join("origins").join(name);
        scratch.write(
            &format!("origins/{name}/Cargo.toml"),
            &format!("[package]\nname='{name}'\nversion='1.0.0'\nedition='2021'\n"),
        );
        scratch.write(&format!("origins/{name}/src/bin/{name}.rs"), "fn main() {}");
        scratch.write(&format!("origins/{name}/src/bin/greet.rs"), source);
        git::run(&dir, &["init", "-q"]);
        git::run(&dir, &["add", "."]);
        git::run(&dir, &["commit", "-qm", name]);
        let rev = git::run(&dir, &["rev-parse", "HEAD"]);
        run(&[
            "add",
            "--tool",
            name,
            "--git",
            &git::file_url(&dir),
            "--rev",
            &rev,
            "--bin",
            "greet",
        ]);
    }
    scratch::wait_for_flushes(&scratch.0.join("store"), false).unwrap();
    fs::rename(scratch.0.join("store"), scratch.0.join("before")).unwrap();
    run(&["fetch", "--locked"]);
    fs::rename(scratch.0.join("origins"), scratch.0.join("gone")).unwrap();
    let failed = scratch.sr("registry", &["tool", "install", "--locked", "--offline"]);
    assert_eq!(failed.status.code(), Some(1));
    assert!(
        text(&failed.stderr).contains("last tool failed"),
        "{}",
        text(&failed.stderr)
    );
    assert!(!scratch.0.join("store/bin").exists());
    assert_eq!(run(&["tool", "run", "gprobe", "--locked", "--offline"]), "selected\n");
}
