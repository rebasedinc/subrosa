//! The toolchain of the tests: the one that `rust-toolchain.toml` pins, which runs the tests. A test gives it to subrosa
//! through the machine keys of a local toolchain, never through rustup.

pub(crate) fn channel() -> &'static str {
    include_str!("../../rust-toolchain.toml")
        .lines()
        .find_map(|line| line.strip_prefix("channel = \"")?.strip_suffix('"'))
        .unwrap()
}

pub(crate) fn sysroot() -> &'static str {
    static SYSROOT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SYSROOT.get_or_init(|| {
        let output = std::process::Command::new("rustc")
            .args(["--print", "sysroot"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
    })
}

/// The machine keys of each fixture command. An empty `dist` installs no toolchain from the network. `store-free` 0
/// stops the headroom sweep: with the default, an outcome depends on the free bytes of the host. A test of headroom
/// sets `store-free` after these keys, and the later value holds.
pub(crate) fn keys(channel: &str, sysroot: &str) -> [(String, String); 3] {
    [
        (format!("toolchains.{channel}"), sysroot.to_owned()),
        ("dist".to_owned(), String::new()),
        ("store-free".to_owned(), "0".to_owned()),
    ]
}
