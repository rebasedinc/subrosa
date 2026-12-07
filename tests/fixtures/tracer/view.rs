extern crate proc_macro;

use std::{env, fs, path::Path};

/// The expanding compile's view. Reports private-operation Cargo files, read-only facts as stored, and its package's
/// `Cargo.toml`. It also examines `/Cargo.toml`, where a search for a workspace manifest ends.
#[proc_macro]
pub fn seen(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let _ = Path::new("/Cargo.toml").exists();
    let manifest = format!("{}/Cargo.toml", env::var("CARGO_MANIFEST_DIR").unwrap());
    let manifest = fs::read_to_string(manifest).unwrap();
    let report = env::var("SUBROSA_CARGO_REPORT").unwrap();
    let private = Path::new(&report).parent().unwrap();
    let cargo = private.join("cargo").exists();
    let facts = fs::metadata(private.join("facts")).unwrap().permissions().readonly();
    format!("pub const SEEN: &str = {:?};", format!("{cargo} {facts}\n{manifest}"))
        .parse()
        .unwrap()
}
