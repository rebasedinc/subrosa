//! A test that reads its whole process: libtest runs the other tests of a binary as threads of the same process.

/// Gives whether this process is the one that runs the test `name` alone. Else it runs this binary again with that test
/// alone, as a child with `SUBROSA_TEST_ALONE`, and checks that the test passed there.
pub(crate) fn alone(name: &str) -> bool {
    if std::env::var_os("SUBROSA_TEST_ALONE").is_some() {
        return true;
    }
    let alone = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--test-threads", "1"])
        .env("SUBROSA_TEST_ALONE", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&alone.stdout);
    assert!(alone.status.success() && stdout.contains("1 passed"), "{stdout}");
    false
}
