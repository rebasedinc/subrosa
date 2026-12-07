extern crate proc_macro;

/// The facts of the compile that expands the macro, from the file that `RUST_BUILD_FACTS` names.
#[proc_macro]
pub fn facts(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let facts = std::fs::read_to_string(std::env::var("RUST_BUILD_FACTS").unwrap()).unwrap();
    format!("const FACTS: &str = {facts:?};").parse().unwrap()
}
