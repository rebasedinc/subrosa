//! A documentation generator queries a regular file with the Windows API.
extern crate proc_macro;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileAttributesA(name: *const u8) -> u32;
    fn GetCompressedFileSizeA(name: *const u8, high: *mut u32) -> u32;
    fn GetCompressedFileSizeW(name: *const u16, high: *mut u32) -> u32;
}

#[proc_macro]
pub fn file(query: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let narrow = c"subrosa.toml";
    let wide: Vec<_> = "subrosa.toml".encode_utf16().chain([0]).collect();
    let mut high = 0;
    // SAFETY: each name is terminated and the high word remains writable through the call.
    let value = unsafe {
        match query.to_string().as_str() {
            "attributes" => GetFileAttributesA(narrow.as_ptr().cast()),
            "allocated" => GetCompressedFileSizeA(narrow.as_ptr().cast(), &raw mut high),
            "wide" => GetCompressedFileSizeW(wide.as_ptr(), &raw mut high),
            _ => unreachable!(),
        }
    };
    assert_ne!(value, u32::MAX);
    format!("pub const VALUE: u64 = {};", u64::from(high) << 32 | u64::from(value)).parse().unwrap()
}
