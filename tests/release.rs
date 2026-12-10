//! An installed binary verifies the receipt of a release and restores its previous executable.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use crate::support::{origin, scratch};

/// The release of this host, as the release workflow names it, and the program in it.
const RELEASE: (&str, &str) = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    ("subrosa-x86_64-unknown-linux-gnu.tar.gz", "sr")
} else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    ("subrosa-aarch64-unknown-linux-gnu.tar.gz", "sr")
} else if cfg!(target_os = "macos") {
    ("subrosa-aarch64-apple-darwin.tar.gz", "sr")
} else {
    ("subrosa-x86_64-pc-windows-msvc.zip", "sr.exe")
};

/// The version and the revision that each fixture release states (`tests/fixtures/release/make.py`).
const VERSION: &str = "0.1.0";
const REVISION: &str = "0000000000000000000000000000000000000000";

/// The body of the program in each fixture release.
const NEW: &[u8] = b"new sr\n";

fn sr(bin: &Path, program: &str, releases: &Path, words: &[&str]) -> Output {
    let releases = format!("releases={}", releases.display());
    Command::new(bin.join(program))
        .args(["--set", &releases])
        .args(words)
        .env_clear()
        .envs([scratch::admission().unwrap()])
        // Windows loads no socket provider for a process with no `SystemRoot` (os error 10106).
        .envs(std::env::var_os("SystemRoot").map(|root| ("SystemRoot", root)))
        .output()
        .unwrap()
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/release")
}

/// Contract (`docs/specs/v0.1.md`, install): the host installer checks the signed checksum, the version, and the
/// revision before it writes the executable. With no argument it takes the release that the directory holds. On
/// Windows, each install runs in a console of code page 65001, as the GitHub runner sets, and another `tar` is first on
/// `PATH`, as in Git Bash. Catches an installer that takes another version or another revision than the one asked, a
/// newline that a text redirect adds, which rejects the genuine receipt, a byte order mark of that code page before the
/// message to ssh-keygen ("incorrect signature"), and an extraction by the first `tar` on `PATH`. Oracle: the signed
/// fixture release of `tests/fixtures/release`, which states version 0.1.0 and the all-zero revision.
#[test]
fn the_host_installer_accepts_only_the_signed_release_that_it_asks_for() {
    let scratch = scratch::Scratch::new("first-install").unwrap();
    let bin = scratch.join("bin");
    let installer = Path::new(env!("CARGO_MANIFEST_DIR")).join("installer");
    #[cfg(windows)]
    let path = {
        let system = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32");
        let other = scratch.join("other");
        fs::create_dir(&other).unwrap();
        fs::copy(system.join("whoami.exe"), other.join("tar.exe")).unwrap();
        let path = std::env::var_os("PATH").unwrap();
        std::env::join_paths(std::iter::once(other).chain(std::env::split_paths(&path))).unwrap()
    };
    let install = |words: &[&str]| {
        #[cfg(windows)]
        let mut command = {
            use std::os::windows::process::CommandExt as _;
            let script = installer.join("install.ps1");
            let mut shell = Command::new("cmd");
            shell
                .raw_arg(format!(
                    "/d /s /c \"chcp 65001 >nul && powershell -NoProfile -NonInteractive -File \"{}\" {}\"",
                    script.display(),
                    words.join(" ")
                ))
                // A console of its own, so the code page of the console of the test stays.
                .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
                .env("PATH", &path);
            shell
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut shell = Command::new("sh");
            shell.arg(installer.join("install.sh")).args(words);
            shell
        };
        command
            .current_dir(&*scratch)
            .env("SUBROSA_INSTALL", &bin)
            .env("SUBROSA_RELEASES", fixture())
            .output()
            .unwrap()
    };
    let file = bin.join(RELEASE.1);
    for refused in [&["0.2.0"][..], &[VERSION, &"1".repeat(40)]] {
        assert!(matches!(install(refused).status.code(), Some(code) if code != 0));
        assert!(!file.exists());
    }
    let valid = install(&[]);
    assert_eq!(
        valid.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&valid.stderr)
    );
    assert_eq!(fs::read(file).unwrap(), NEW);
}

/// An update preserves the running program when the bytes, the signer, or the version differ, and when its argument
/// is no version. Rollback must work from the previous executable when the new executable cannot start.
/// The installed and candidate executable bytes supply the expected states. A refusal cannot replace either
/// file.
#[test]
fn an_update_keeps_the_previous_version_and_a_rollback_restores_it() {
    let scratch = scratch::Scratch::new("self-update").unwrap();
    let (archive, program) = RELEASE;
    let previous = program.replacen("sr", "sr-previous", 1);
    let bin = scratch.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_sr"), bin.join(program)).unwrap();
    let running = fs::read(bin.join(program)).unwrap();
    let mirror = scratch.join("mirror");
    fs::create_dir_all(&mirror).unwrap();
    let receipt = format!("{archive}.sha256.sig");
    fs::copy(fixture().join(&receipt), mirror.join(&receipt)).unwrap();
    fs::write(mirror.join(archive), b"changed archive bytes").unwrap();
    let other = scratch.join("other");
    fs::create_dir(&other).unwrap();
    fs::copy(fixture().join(archive), other.join(archive)).unwrap();
    fs::copy(fixture().join(format!("{receipt}.other")), other.join(&receipt)).unwrap();
    for (dir, version) in [
        (other, VERSION),
        (mirror, VERSION),
        (fixture(), "0.2.0"),
        (fixture(), REVISION),
    ] {
        let refused = sr(&bin, program, &dir, &["self", "update", version]);
        assert_eq!(refused.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&refused.stderr).starts_with("error[SR7016]:"));
    }
    assert!(
        fs::read(bin.join(program)).unwrap() == running,
        "a refused archive changed `sr`"
    );
    assert!(!bin.join(&previous).exists());

    let update = &["self", "update", VERSION];
    let rollback = &["self", "rollback"];
    let succeeds = |executable: &str, args: &[&str]| {
        let result = sr(&bin, executable, &fixture(), args);
        assert_eq!(
            result.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    succeeds(program, update);
    assert_eq!(fs::read(bin.join(program)).unwrap(), NEW);
    assert!(
        fs::read(bin.join(&previous)).unwrap() == running,
        "the update lost the running version"
    );

    // The old installer could stop after exchanging the executable but before naming the displaced copy.
    let displaced = format!("{program}.4123.0");
    fs::rename(bin.join(&previous), bin.join(&displaced)).unwrap();
    succeeds(&displaced, update);
    assert!(fs::read(bin.join(&previous)).unwrap() == running);
    // The new program cannot run, so the previous one rolls back.
    succeeds(&previous, rollback);
    assert!(
        fs::read(bin.join(program)).unwrap() == running,
        "the rollback did not restore `sr`"
    );
    assert_eq!(fs::read(bin.join(&previous)).unwrap(), NEW);

    // The candidate reached its pending name. The active name moved, then the installer stopped.
    fs::rename(bin.join(&previous), bin.join(".sr-pending")).unwrap();
    fs::rename(bin.join(program), bin.join(&previous)).unwrap();
    succeeds(&previous, update);
    assert_eq!(fs::read(bin.join(program)).unwrap(), NEW);
    assert!(fs::read(bin.join(&previous)).unwrap() == running);

    // A retry must finish an interrupted rollback exactly once.
    fs::rename(bin.join(&previous), bin.join(".sr-rollback")).unwrap();
    succeeds(&displaced, rollback);
    assert!(fs::read(bin.join(program)).unwrap() == running);
    assert_eq!(fs::read(bin.join(&previous)).unwrap(), NEW);
    // Recovery can replace the very executable that runs the retry.
    fs::rename(bin.join(&previous), bin.join(".sr-pending")).unwrap();
    succeeds(program, update);
    assert_eq!(fs::read(bin.join(program)).unwrap(), NEW);
    assert!(fs::read(bin.join(&previous)).unwrap() == running);
    // An older fallback could leave the active name absent and the displaced executable callable.
    fs::remove_file(bin.join(&displaced)).unwrap();
    fs::remove_file(bin.join(program)).unwrap();
    fs::rename(bin.join(&previous), bin.join(&displaced)).unwrap();
    succeeds(&displaced, update);
    assert_eq!(fs::read(bin.join(program)).unwrap(), NEW);
    assert!(fs::read(bin.join(&previous)).unwrap() == running);
}

/// Legacy names and equal file times cannot identify the previous executable. A signed choice preserves each copy.
/// The two interrupted states cover archival and activation. A confirmed retry must keep the original rollback.
#[test]
fn a_verified_release_recovers_an_ambiguous_installation_once() {
    const EMPTY: &str = "b3:af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262";
    let scratch = scratch::Scratch::new("legacy-release").unwrap();
    for step in 0..3 {
        let bin = scratch.join(step.to_string());
        fs::create_dir(&bin).unwrap();
        let program = bin.join(RELEASE.1);
        let previous = bin.join(RELEASE.1.replacen("sr", "sr-previous", 1));
        let numbered = program.with_added_extension("4100.0");
        let damaged = program.with_added_extension("4100.1");
        let unreadable = program.with_added_extension("4100.2");
        let helper = format!("installer{}", std::env::consts::EXE_SUFFIX);
        fs::copy(env!("CARGO_BIN_EXE_sr"), bin.join(&helper)).unwrap();
        let run = |args: &[&str]| sr(&bin, &helper, &fixture(), args);
        let files: [(&Path, &[u8]); 4] = [
            (&program, b"active"),
            (&previous, b"older"),
            (&numbered, NEW),
            (&damaged, b""),
        ];
        for (path, bytes) in files {
            fs::write(path, bytes).unwrap();
            let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(time)
                .unwrap();
        }
        fs::create_dir(&unreadable).unwrap();
        let update = &["self", "update", VERSION];
        let rollback = &["self", "rollback"];
        if step == 0 {
            for request in [&rollback[..], &["self", "update"], &rollback[..]] {
                let refused = run(request);
                let error = String::from_utf8(refused.stderr).unwrap();
                assert_eq!(refused.status.code(), Some(1), "{error}");
                assert!(
                    error.starts_with("error[SR5074]") && error.contains("self update VERSION"),
                    "{error}"
                );
                let notes: std::collections::BTreeMap<_, _> = error
                    .lines()
                    .filter_map(|line| line.strip_prefix("  = note: `")?.rsplit_once("` "))
                    .filter(|(path, _)| Path::new(path).is_absolute())
                    .map(|(path, detail)| (fs::canonicalize(path).unwrap(), detail))
                    .collect();
                let reported = |path: &Path| notes.get(&path.canonicalize().unwrap()).copied();
                for (path, bytes) in files {
                    let digest = subrosa::digest::B3::of(bytes).to_string();
                    assert_eq!(reported(path), Some(digest.as_str()), "{error}");
                    assert_eq!(fs::read(path).unwrap(), bytes);
                }
                assert_eq!(reported(&damaged), Some(EMPTY), "{error}");
                assert_eq!(
                    reported(&unreadable),
                    Some("the candidate is not a regular file"),
                    "{error}"
                );
                assert!(unreadable.is_dir());
            }
            let refused = run(&["self", "update", "0.2.0"]);
            assert!(String::from_utf8(refused.stderr).unwrap().starts_with("error[SR7016]"));
            for (path, bytes) in files {
                assert_eq!(fs::read(path).unwrap(), bytes);
            }
        } else {
            // The signed choice reached disk. Archival moved one file before the first interruption.
            fs::write(bin.join(".sr-recovery"), NEW).unwrap();
            fs::rename(&numbered, numbered.with_added_extension("legacy-0")).unwrap();
            if step == 2 {
                // A second interruption came after archival and backup, before activation.
                for path in [&damaged, &unreadable, &previous] {
                    fs::rename(path, path.with_added_extension("legacy-0")).unwrap();
                }
                fs::rename(bin.join(".sr-recovery"), bin.join(".sr-pending")).unwrap();
                fs::rename(&program, &previous).unwrap();
            }
        }
        for _ in 0..2 {
            let result = run(update);
            assert_eq!(
                result.status.code(),
                Some(0),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert_eq!(fs::read(&program).unwrap(), NEW);
            assert_eq!(fs::read(&previous).unwrap(), b"active");
            for (path, bytes) in &files[1..] {
                assert_eq!(fs::read(path.with_added_extension("legacy-0")).unwrap(), *bytes);
                assert!(!path.with_added_extension("legacy-1").exists());
            }
            assert!(unreadable.with_added_extension("legacy-0").is_dir());
        }
        let result = run(rollback);
        assert_eq!(
            result.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(fs::read(program).unwrap(), b"active");
        assert_eq!(fs::read(previous).unwrap(), NEW);
    }
}

/// Contract (`docs/specs/v0.1.md`, install): with the URL of the releases of a GitHub repository, `sr self update`
/// takes the archive and its receipt of the latest release, and those of the release of a version that it names. Catches
/// an update that asks GitHub for another path, which no release answers, so no public update works. Oracle: the
/// paths of the release assets of GitHub, `latest/download/<file>` and `download/<tag>/<file>`, and the subrosa
/// release tag, `subrosa-v<version>`, written by hand.
#[test]
fn an_update_asks_for_the_latest_release_or_for_the_tag_of_a_version() {
    let scratch = scratch::Scratch::new("release-urls").unwrap();
    let (archive, program) = RELEASE;
    let bin = scratch.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_sr"), bin.join(program)).unwrap();
    // Each release of the origin holds the files of the fixture release, which states version 0.1.0.
    let (url, log) = origin::origin(|asked| {
        let name = asked.path.rsplit('/').next().unwrap_or_default();
        fs::read(fixture().join(name)).map_or((404, Vec::new(), Vec::new()), |bytes| (200, Vec::new(), bytes))
    });
    let asked = |dir: &str| {
        vec![
            format!("{dir}/{archive} 200"),
            format!("{dir}/{archive}.sha256.sig 200"),
        ]
    };
    let other = sr(&bin, program, Path::new(&url), &["self", "update", "0.2.0"]);
    assert_eq!(other.status.code(), Some(1));
    let refused = String::from_utf8_lossy(&other.stderr);
    assert!(refused.starts_with("error[SR7016]:"), "{refused}");
    assert_eq!(origin::taken(&log), asked("/download/subrosa-v0.2.0"));
    let latest = sr(&bin, program, Path::new(&url), &["self", "update"]);
    assert_eq!(
        latest.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&latest.stderr)
    );
    assert_eq!(origin::taken(&log), asked("/latest/download"));
    assert_eq!(fs::read(bin.join(program)).unwrap(), NEW);
}

/// Runs the step `step` of `installer/action.sh` of the checkout `root` of the action, with the files of a runner
/// below `dir`. Gives its exit code, its stdout, its stderr, and the text of `GITHUB_PATH`, `GITHUB_ENV`, and
/// `GITHUB_OUTPUT`, each empty when not written.
#[cfg(unix)]
fn action(
    root: &Path,
    dir: &Path,
    step: &str,
    vars: &[(&str, &std::ffi::OsStr)],
) -> (Option<i32>, String, String, [String; 3]) {
    let files = ["path", "env", "output"].map(|name| dir.join(name));
    let output = Command::new("sh")
        .arg(root.join("installer/action.sh"))
        .arg(step)
        .current_dir(dir)
        .env("RUNNER_TEMP", dir.join("temp"))
        .env("RUNNER_OS", if cfg!(target_os = "macos") { "macOS" } else { "Linux" })
        .env("GITHUB_PATH", &files[0])
        .env("GITHUB_ENV", &files[1])
        .env("GITHUB_OUTPUT", &files[2])
        .envs(vars.iter().copied())
        .output()
        .unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    let written = files.map(|file| fs::read_to_string(file).unwrap_or_default());
    (output.status.code(), text(output.stdout), text(output.stderr), written)
}

/// Contract (`action.yml`): the step that installs `sr` verifies the signed digest and the version of the release with
/// the installer, with no token, and prints one line: the version, the archive, and its digest. With no input
/// `version`, it installs the version of the `Cargo.toml` of the action, and the release must state the commit of the
/// action. It puts `sr` on the path of the job, the store below the temporary directory of the runner, and the checksum
/// of the words `run` in the output of the step. A reference that is no full revision, a release of another commit, or
/// an archive that fails verification fails the step with an annotation that gives its cause and the output of the
/// installer, and gives the job no file. The annotation escapes `%`, CR, and LF, so no line of an input or of the
/// output of the installer is a workflow command. The step that runs `sr` gives it each word of `run` as one argument,
/// and no word is a glob. Catches an action that installs an archive with no verification, installs the release of
/// another commit than its own, prints the output of the installer on a pass or hides it on a failure, takes the name
/// of a branch for a release, runs a workflow command from a line of its input, or expands a word such as `test:a*` to
/// file names. Oracle: the release fixture and its `.sha256` file (`SOURCE.md`), the file formats and the escapes of
/// the workflow commands of the runner of GitHub, `cksum` of `ci` (2157861084) by hand, and the output of the
/// installer alone. On a Windows runner, a stub of Windows PowerShell stands for `install.ps1`, which
/// `the_host_installer_accepts_only_the_signed_release_that_it_asks_for` checks on Windows.
#[cfg(unix)]
#[test]
fn the_action_installs_only_the_signed_release_and_gives_sr_each_word() {
    let scratch = scratch::Scratch::new("action").unwrap();
    let (archive, program) = RELEASE;
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR"));
    let releases = fixture().into_os_string();
    let ci = std::ffi::OsStr::new("ci");
    let step = |name: &str, root: &Path, version: &str, revision: &str, releases: &std::ffi::OsStr| {
        let dir = scratch.join(name);
        fs::create_dir_all(dir.join("temp")).unwrap();
        let vars = [
            ("VERSION", std::ffi::OsStr::new(version)),
            ("REVISION", std::ffi::OsStr::new(revision)),
            ("RUN", ci),
            ("SUBROSA_RELEASES", releases),
        ];
        (dir.clone(), action(root, &dir, "install", &vars))
    };
    // The annotation of an install that the installer alone refuses with these arguments.
    let failed = |version: &str, revision: &str, releases: &std::ffi::OsStr| {
        let alone = Command::new("sh")
            .arg("-c")
            .arg("sh \"$0\" \"$1\" \"$2\" 2>&1")
            .arg(checkout.join("installer/install.sh"))
            .args([version, revision])
            .env("SUBROSA_INSTALL", scratch.join("alone"))
            .env("SUBROSA_RELEASES", releases)
            .output()
            .unwrap();
        let alone = String::from_utf8(alone.stdout).unwrap();
        let escaped = alone
            .trim_end_matches('\n')
            .replace('%', "%25")
            .replace('\r', "%0D")
            .replace('\n', "%0A");
        format!("::error::the installer of sr failed:%0A{escaped}\n")
    };

    // The input `version` names the release. The action then checks no revision.
    let (dir, (code, stdout, stderr, written)) = step("signed", checkout, VERSION, "main", &releases);
    let checksum = fs::read_to_string(fixture().join(format!("{archive}.sha256"))).unwrap();
    let (digest, named) = checksum.trim_end().split_once("  ").unwrap();
    let installed = format!("Installed sr {VERSION} from {named}, SHA-256 {digest}\n");
    let temp = dir.join("temp").display().to_string();
    assert_eq!((code, stdout, stderr), (Some(0), installed.clone(), String::new()));
    let wanted = [
        format!("{temp}/subrosa-bin\n"),
        format!("SUBROSA_STORE={temp}/subrosa-store\n"),
        "run=2157861084\n".to_owned(),
    ];
    assert_eq!(written, wanted);
    assert_eq!(fs::read(dir.join("temp/subrosa-bin").join(program)).unwrap(), NEW);

    // With no input `version`, the action installs the version of its own Cargo.toml, built from its own commit.
    let pinned = scratch.join("pinned");
    fs::create_dir_all(pinned.join("installer")).unwrap();
    for script in ["action.sh", "install.sh"] {
        fs::copy(
            checkout.join("installer").join(script),
            pinned.join("installer").join(script),
        )
        .unwrap();
    }
    let manifest = format!("[package]\nname = \"subrosa\"\nversion = \"{VERSION}\"\n");
    fs::write(pinned.join("Cargo.toml"), manifest).unwrap();
    let (dir, (code, stdout, stderr, _)) = step("commit", &pinned, "", REVISION, &releases);
    assert_eq!((code, stdout, stderr), (Some(0), installed, String::new()));
    assert_eq!(fs::read(dir.join("temp/subrosa-bin").join(program)).unwrap(), NEW);
    let other = "1".repeat(40);
    let (dir, refused) = step("other-commit", &pinned, "", &other, &releases);
    let annotation = failed(VERSION, &other, &releases);
    assert_eq!(refused, (Some(1), annotation, String::new(), Default::default()));
    assert!(!dir.join("temp/subrosa-bin").join(program).exists());

    let unpinned = "::error::`main%25%0D%0A::warning::x` is no full Git revision. Pin the action to the commit of a \
                    release, or set its input `version` to the version of a release of sr.\n";
    let (_, refused) = step("branch", checkout, "", "main%\r\n::warning::x", &releases);
    assert_eq!(
        refused,
        (Some(1), unpinned.to_owned(), String::new(), Default::default())
    );

    // An archive with other bytes and the receipt of the release.
    let mirror = scratch.join("mirror");
    fs::create_dir_all(&mirror).unwrap();
    let receipt = format!("{archive}.sha256.sig");
    fs::copy(fixture().join(&receipt), mirror.join(&receipt)).unwrap();
    fs::write(mirror.join(archive), b"changed archive bytes").unwrap();
    let annotation = failed(VERSION, "", mirror.as_os_str());
    let (dir, refused) = step("changed", checkout, VERSION, "", mirror.as_os_str());
    assert_eq!(refused, (Some(1), annotation, String::new(), Default::default()));
    assert!(!dir.join("temp/subrosa-bin").join(program).exists());

    // Stubs of the programs that a step runs, first on the path, as the job finds them.
    let bin = scratch.join("stub");
    fs::create_dir_all(&bin).unwrap();
    let stub = |name: &str, body: &str| {
        fs::write(bin.join(name), format!("#!/bin/sh\n{body}")).unwrap();
        fs::set_permissions(bin.join(name), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    };
    let path = std::env::var_os("PATH").unwrap();
    let path = std::env::join_paths([bin.clone()].into_iter().chain(std::env::split_paths(&path))).unwrap();

    // A Windows runner runs `install.ps1` with Windows PowerShell, whose lines end with CR LF, and the path of the job
    // takes a Windows directory. The stub fails unless it gets the arguments and the directory of the step: the
    // version, and an empty revision.
    let dir = scratch.join("windows");
    fs::create_dir_all(dir.join("temp")).unwrap();
    let ps1 = checkout.join("installer/install.ps1");
    let temp = dir.join("temp").display().to_string();
    let windows = "subrosa-x86_64-pc-windows-msvc.zip";
    stub(
        "powershell",
        &format!(
            "[ \"$*\" = '-NoProfile -NonInteractive -File {} {VERSION} ' ] && [ \"$SUBROSA_INSTALL\" = \
             '{temp}\\subrosa-bin' ] || exit 9\nprintf '{digest}  {windows}\\r\\nInstalled\\r\\n'\n",
            ps1.display()
        ),
    );
    let vars = [
        ("VERSION", std::ffi::OsStr::new(VERSION)),
        ("REVISION", std::ffi::OsStr::new("main")),
        ("RUN", ci),
        ("RUNNER_OS", std::ffi::OsStr::new("Windows")),
        ("PATH", path.as_os_str()),
    ];
    let (code, stdout, stderr, written) = action(checkout, &dir, "install", &vars);
    let installed = format!("Installed sr {VERSION} from {windows}, SHA-256 {digest}\n");
    assert_eq!((code, stdout, stderr), (Some(0), installed, String::new()));
    assert_eq!(written[0], format!("{temp}\\subrosa-bin\n"));

    // The run step finds `sr` on the path, as the job does after the install step.
    stub("sr", "printf '%s\\n' \"$@\"\n");
    let globbed = scratch.join("globbed");
    fs::create_dir_all(&globbed).unwrap();
    fs::write(globbed.join("test:abc"), "").unwrap();
    let vars = [
        ("RUN", std::ffi::OsStr::new("test  -p app\ttest:a* *")),
        ("PATH", path.as_os_str()),
    ];
    let (code, stdout, stderr, _) = action(checkout, &globbed, "run", &vars);
    assert_eq!(
        (code, stdout.as_str(), stderr.as_str()),
        (Some(0), "test\n-p\napp\ntest:a*\n*\n", "")
    );
}
