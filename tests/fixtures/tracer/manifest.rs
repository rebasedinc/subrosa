extern crate proc_macro;

use std::{env, fs, process::Command};

/// The expanding package's dependency name for `util`, found in its `Cargo.toml` as `proc-macro-crate` does. Includes
/// all locked packages from the workspace named by `$CARGO locate-project`.
fn read() -> (String, String) {
    let manifest = format!("{}/Cargo.toml", env::var("CARGO_MANIFEST_DIR").unwrap());
    fs::metadata(&manifest).unwrap();
    let output = Command::new(env::var("CARGO").unwrap())
        .args(["locate-project", "--workspace", "--message-format=plain"])
        .arg(format!("--manifest-path={manifest}"))
        .output()
        .unwrap();
    let workspace = String::from_utf8(output.stdout).unwrap();
    assert!(fs::read_to_string(workspace.trim()).unwrap().contains("[workspace]"));
    let text = fs::read_to_string(&manifest).unwrap();
    let line = text.lines().find(|line| line.contains("path = \"../util\"")).unwrap();
    let name = line.split(' ').next().unwrap().to_owned();
    let lock = fs::read_to_string(workspace.trim().replace("Cargo.toml", "Cargo.lock")).unwrap();
    let packages: Vec<&str> = (lock.lines())
        .filter_map(|line| line.strip_prefix("name = \"")?.strip_suffix('"'))
        .collect();
    (name, packages.join(","))
}

#[proc_macro]
pub fn crate_name(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let (name, packages) = read();
    format!("pub const NAME: &str = {name:?};\npub const PACKAGES: &str = {packages:?};")
        .parse()
        .unwrap()
}
