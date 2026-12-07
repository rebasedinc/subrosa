//! URL fuzz target. The input, as UTF-8, is a URL. The reader never panics. Each parsed URL has a lowercase host, a
//! nonzero port, and a path that starts with `/`. Its printed form parses to the same URL.

#![no_main]

use subrosa::sys::net::client::Url;

fn run(data: &[u8]) {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(url) = Url::parse(text) else {
        return;
    };
    assert_eq!(url.host(), url.host().to_ascii_lowercase(), "a host keeps upper case");
    assert_ne!(url.port(), 0, "a port of 0");
    assert!(url.path().starts_with('/'), "a path that does not start with /");
    assert_eq!(
        Url::parse(&url.to_string()).as_ref().ok(),
        Some(&url),
        "{url} reads back as another URL"
    );
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
