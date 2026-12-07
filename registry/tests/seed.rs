//! Signing input travels through standard input. The existing log bytes stay equal.

use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

/// Contract: redirected seed input preserves the key and checkpoint formats.
/// Catches seed parsing that changes signatures, accepts extra bytes, or exposes input in errors.
/// Oracle: the committed log fixture and verifier key agree with the Go signed-note implementation.
#[test]
fn redirected_seed_keeps_the_log_bytes() {
    let root = std::env::temp_dir().join(format!("sr-registry-seed-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/log");
    let run = |output: &Path, seed: &[u8]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_registry"))
            .arg("log")
            .arg(output)
            .arg("example.com/log")
            .arg(fixture.join("base.entries"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(seed).unwrap();
        child.wait_with_output().unwrap()
    };
    for (case, ending) in ["", "\n", "\r\n"].iter().enumerate() {
        let output = root.join(case.to_string());
        let result = run(&output, format!("{}{ending}", "01".repeat(32)).as_bytes());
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
        let result = run(&output, seed);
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
    fs::remove_dir_all(root).unwrap();
}
