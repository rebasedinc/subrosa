use super::open;

/// Contract (`sys::dylib`): an open of a library that does not load names the library. A symbol that an open library
/// lacks names the symbol. Catches an open that takes no handle as success, an open with no binding mode, and a
/// missing symbol taken as an address. Oracle: dlopen(3) needs `RTLD_LAZY` or `RTLD_NOW`.
#[test]
fn a_missing_library_or_symbol_has_its_name() {
    assert_eq!(
        open(c"libts-missing.so"),
        Err("cannot open libts-missing.so".to_owned())
    );
    #[cfg(target_os = "linux")]
    let path = c"libc.so.6";
    #[cfg(target_os = "macos")]
    let path = c"/usr/lib/libSystem.B.dylib";
    let library = open(path).unwrap();
    assert_eq!(
        super::symbol(library, c"sr_missing"),
        Err("no symbol sr_missing".to_owned())
    );
}
