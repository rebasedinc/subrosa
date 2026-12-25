//! Signing input travels through standard input. The existing log bytes stay equal.

use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

fn run(output: &Path, seed: &[u8], entries: &Path) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_registry"))
        .arg("log")
        .arg(output)
        .arg("example.com/log")
        .arg(entries)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the writer starts");
    let input = child.stdin.as_mut().expect("the seed has a pipe");
    input.write_all(seed).expect("the writer reads the seed");
    child.wait_with_output().expect("the writer ends")
}

/// Contract: redirected seed input preserves the key and checkpoint formats.
/// Catches seed parsing that changes signatures, accepts extra bytes, or exposes input in errors.
/// Oracle: the committed log fixture and verifier key agree with the Go signed-note implementation.
#[test]
fn redirected_seed_keeps_the_log_bytes() {
    let root = std::env::temp_dir().join(format!("sr-registry-seed-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/log");
    let entries = fixture.join("base.entries");
    for (case, ending) in ["", "\n", "\r\n"].iter().enumerate() {
        let output = root.join(case.to_string());
        let result = run(&output, format!("{}{ending}", "01".repeat(32)).as_bytes(), &entries);
        assert!(result.status.success(), "{:?}", result.stderr);
        for path in [
            "checkpoint",
            "tile/0/000.p/6",
            "al/ph/alpha",
            "be/ta/beta",
            "ga/mm/gamma",
        ] {
            assert_eq!(
                fs::read(output.join(path)).unwrap(),
                fs::read(fixture.join("base").join(path)).unwrap()
            );
        }
    }
    for (case, seed) in [
        vec![],
        vec![b'0'; 63],
        vec![b'0'; 65],
        vec![b'z'; 64],
        vec![0xff; 64],
        b"+1".repeat(32),
    ]
    .iter()
    .enumerate()
    {
        let output = root.join(format!("bad-{case}"));
        let result = run(&output, seed, &entries);
        assert_eq!(result.status.code(), Some(1));
        let error = if case == 4 {
            "cannot read the seed"
        } else {
            "the seed is not 64 hex digits"
        };
        assert_eq!(
            String::from_utf8(result.stderr).unwrap(),
            format!("registry: {error}\n")
        );
        assert_eq!(result.stdout, b"");
        assert!(!output.exists());
    }
    let seed = "01".repeat(32);
    let malformed = root.join("invalid.entries");
    let text = fs::read_to_string(&entries).unwrap();
    for name in ["nested/name", "bad.name", "NUL"] {
        fs::write(&malformed, text.replacen("alpha", name, 1)).unwrap();
        let output = root.join("invalid-output");
        let result = run(&output, seed.as_bytes(), &malformed);
        assert_eq!(result.status.code(), Some(1));
        assert_eq!(
            result.stderr,
            b"registry: line 1: an entry has an invalid package name\n"
        );
        assert!(!output.exists());
    }
    let line = text.lines().next().unwrap();
    fs::write(&malformed, format!("{line}\n{line}\n")).unwrap();
    let output = root.join("duplicate");
    let result = run(&output, seed.as_bytes(), &malformed);
    assert_eq!(result.status.code(), Some(1));
    assert_eq!(result.stderr, b"registry: line 2: duplicate version 1.0.0 of alpha\n");
    assert!(!output.exists());
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let native = root.join(std::ffi::OsStr::from_bytes(b"native-\xff"));
        let list = native.with_extension("entries");
        match fs::copy(&entries, &list) {
            Ok(_) => {
                let result = run(&native, seed.as_bytes(), &list);
                assert_eq!(result.status.code(), Some(0), "{:?}", result.stderr);
                assert_eq!(
                    fs::read(native.join("checkpoint")).unwrap(),
                    fs::read(fixture.join("base/checkpoint")).unwrap()
                );
            }
            Err(_) => {
                // APFS refuses this name. The command must report the native read error.
                let cause = fs::read(&list).unwrap_err();
                let result = run(&native, seed.as_bytes(), &list);
                assert_eq!(result.status.code(), Some(1));
                assert_eq!(
                    String::from_utf8(result.stderr).unwrap(),
                    format!("registry: {}: {cause}\n", list.display())
                );
            }
        }
    }
    let outside = root.join("saved");
    fs::write(&outside, b"original").unwrap();
    let output = root.join("linked-file");
    fs::create_dir_all(output.join("al/ph")).unwrap();
    fs::hard_link(&outside, output.join("al/ph/alpha")).unwrap();
    let result = run(&output, seed.as_bytes(), &entries);
    assert_eq!(result.status.code(), Some(0), "{:?}", result.stderr);
    assert_eq!(fs::read(&outside).unwrap(), b"original");
    assert_eq!(
        fs::read(output.join("al/ph/alpha")).unwrap(),
        fs::read(fixture.join("base/al/ph/alpha")).unwrap()
    );
    #[cfg(unix)]
    {
        let output = root.join("linked-dir");
        fs::create_dir(&output).unwrap();
        std::os::unix::fs::symlink(&root, output.join("al")).unwrap();
        let result = run(&output, seed.as_bytes(), &entries);
        assert_eq!(result.status.code(), Some(1));
        assert!(String::from_utf8(result.stderr).unwrap().contains("is a link"));
        assert!(!root.join("ph").exists());
        assert!(!output.join("checkpoint").exists());
    }
    fs::remove_dir_all(root).unwrap();
}

/// An interrupted extension resumes from the published checkpoint. A conflicting prefix preserves the first history.
/// The independent checkpoint and lookup fixtures fix the expected output after recovery.
#[test]
fn a_writer_resumes_and_preserves_each_first_observation() {
    let root = std::env::temp_dir().join(format!("sr-log-resume-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/log");
    let all = fixture.join("base.entries");
    let prefix = root.join("prefix");
    let seed = "01".repeat(32);
    let log = root.join("log");
    let entries = fs::read_to_string(&all).unwrap();
    fs::write(&prefix, entries.split_inclusive('\n').take(3).collect::<String>()).unwrap();
    assert_eq!(run(&log, seed.as_bytes(), &prefix).status.code(), Some(0));
    let kept = fs::read(log.join("checkpoint")).unwrap();
    // A directory at the next lookup interrupts publication after the new tiles reach disk.
    fs::create_dir_all(log.join("ga/mm/gamma")).unwrap();
    let interrupted = run(&log, seed.as_bytes(), &all);
    assert_eq!(interrupted.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&interrupted.stderr).contains("ga/mm/gamma"));
    assert_eq!(fs::read(log.join("checkpoint")).unwrap(), kept);
    fs::remove_dir(log.join("ga/mm/gamma")).unwrap();
    assert_eq!(run(&log, seed.as_bytes(), &all).status.code(), Some(0));
    let checkpoint = fs::read(fixture.join("base.cosigned")).unwrap();
    fs::write(log.join("checkpoint"), &checkpoint).unwrap();
    for input in [
        &all,
        &prefix,
        &fixture.join("fork.entries"),
        &fixture.join("repub.entries"),
    ] {
        let result = run(&log, seed.as_bytes(), input);
        if input == &all {
            assert_eq!(result.status.code(), Some(0));
        } else {
            assert_eq!(result.status.code(), Some(1));
            assert_eq!(
                result.stderr,
                b"registry: the input conflicts with the first 6 published entries\n"
            );
        }
        assert_eq!(fs::read(log.join("checkpoint")).unwrap(), checkpoint);
        for path in ["tile/0/000.p/6", "al/ph/alpha", "be/ta/beta", "ga/mm/gamma"] {
            assert_eq!(
                fs::read(log.join(path)).unwrap(),
                fs::read(fixture.join("base").join(path)).unwrap()
            );
        }
    }
    fs::remove_dir_all(root).unwrap();
}

/// An interrupted dump or API read must reproduce the complete signed history after recovery.
#[test]
fn upstream_observations_resume_in_log_order() {
    let result = Command::new("python3")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ingest.py"))
        .arg(env!("CARGO_BIN_EXE_registry"))
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&result.stdout).trim(),
        "interrupted dump and API follow reproduce the complete signed history",
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.status.code(), Some(0));
}
