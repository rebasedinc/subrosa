extern crate proc_macro;

#[cfg(windows)]
static DATA: std::sync::OnceLock<String> = std::sync::OnceLock::new();

#[cfg(windows)]
extern "C" fn initialize() {
    DATA.set(read()).unwrap();
}

#[cfg(windows)]
#[used]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".CRT$XCU")]
static INITIALIZE: extern "C" fn() = initialize;

fn read() -> String {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    std::fs::read_to_string(format!("{dir}/.sqlx/query.json")).unwrap()
}

#[proc_macro]
pub fn query(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    #[cfg(windows)]
    let data = DATA.get().unwrap();
    #[cfg(not(windows))]
    let data = read();
    format!("pub const TYPE: &str = {:?};", data.trim()).parse().unwrap()
}
