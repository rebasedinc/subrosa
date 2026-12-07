//! The campaign rejects invalid worker counts before it changes a report.

use std::{fs, process::Command};

/// A campaign needs at least one worker. Its slots must fit in a Rust slice.
/// Zero workers used to report success. An oversized count could erase a previous report before failing.
#[test]
fn invalid_worker_counts_fail_before_a_worker_starts() {
    let root = std::env::temp_dir().join(format!("sr-campaign-layout-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let index = root.join("index");
    fs::create_dir(&index).unwrap();
    fs::write(
        index.join("app"),
        r#"{"name":"app","vers":"1.0.0","deps":[],"features":{},"cksum":"0000000000000000000000000000000000000000000000000000000000000000","yanked":false}
"#,
    )
    .unwrap();
    for (length, reason) in [
        (0, "a campaign needs at least one worker"),
        (isize::MAX as usize / 32 + 1, "shared mapping exceeds the address space"),
        (usize::MAX / 32 + 2, "shared mapping exceeds the address space"),
    ] {
        let output = root.join(length.to_string());
        fs::create_dir(&output).unwrap();
        let report = output.join("roots.jsonl");
        fs::write(&report, b"previous report\n").unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_resolve-compare"))
            .arg("campaign")
            .arg(&index)
            .arg(&output)
            .args(["--threads", &length.to_string()])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert_eq!(
            String::from_utf8(result.stderr).unwrap().trim_end(),
            format!("resolve-compare: {reason}")
        );
        assert_eq!(fs::read(&report).unwrap(), b"previous report\n");
        assert!(!output.join("summary.txt").exists());
    }
    fs::remove_dir_all(root).unwrap();
}
