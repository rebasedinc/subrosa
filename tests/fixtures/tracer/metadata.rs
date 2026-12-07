extern crate proc_macro;

/// Workspace-root `.sqlx/query.json` text, located as `sqlx::query!` does. `$CARGO metadata --format-version=1
/// --no-deps` runs in the expanding package's directory and identifies the root.
fn read() -> String {
    let cargo = std::env::var("CARGO").unwrap();
    let output = std::process::Command::new(cargo)
        .args(["metadata", "--format-version=1", "--no-deps"])
        .current_dir(std::env::var("CARGO_MANIFEST_DIR").unwrap())
        .output()
        .unwrap();
    assert!(output.status.success(), "cargo metadata failed");
    let text = String::from_utf8(output.stdout).unwrap();
    let (_, rest) = text.split_once("\"workspace_root\":\"").unwrap();
    let (root, _) = rest.split_once('"').unwrap();
    std::fs::read_to_string(format!("{}/.sqlx/query.json", root.replace("\\\\", "\\"))).unwrap()
}

#[proc_macro]
pub fn query(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    format!("pub const TYPE: &str = {:?};", read().trim()).parse().unwrap()
}
