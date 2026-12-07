extern crate proc_macro;

#[proc_macro]
pub fn value(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let dir = std::env::var_os("CARGO_MANIFEST_DIR").unwrap();
    let path = std::path::PathBuf::from(dir).join(".sqlx/query.json");
    let text = std::fs::read_to_string(&path).unwrap();
    let seconds = clock::modified(&path);
    format!("({text:?}, {seconds}u64)").parse().unwrap()
}
