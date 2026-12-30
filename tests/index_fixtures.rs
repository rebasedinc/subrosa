//! Index-line differential fixtures: real lines of the crates.io index and hand-written edge cases, with what the
//! pinned Cargo reads of each. `tools/resolve-compare` generates them. See `tests/fixtures/index/SOURCE.md`.

use std::{fs, path::Path};

use subrosa::format::{index, semver::Version};

#[path = "../tools/resolve-compare/src/record.rs"]
mod record;

fn fixture(name: &str) -> String {
    let path = Path::new("tests/fixtures/index").join(name);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Contract: index lines match pinned Cargo fields, defaults, and `features2` merges. Rejects every
/// line that Cargo rejects. Oracle: the output of `tools/resolve-compare`, made with `cargo-util-schemas` of the
/// pinned Cargo. Catches field/default disagreements and differing acceptance of duplicates or `null`. Also catches
/// differing `rust_version` or `pubtime` parsing. The nonempty merge expectation follows that Cargo merge loop, read
/// by hand.
#[test]
fn index_lines_read_like_cargo() {
    let (lines, expected) = (fixture("lines.jsonl"), fixture("cargo.jsonl"));
    assert_eq!((lines.lines().count(), expected.lines().count()), (79, 79));
    let failures: Vec<String> = (lines.lines().zip(expected.lines()).enumerate())
        .filter_map(|(at, (line, expected))| {
            let found = index::read(line.as_bytes())
                .map_or_else(|| "{\"error\":true}".to_owned(), |read| record::record(&read));
            (found != expected).then(|| format!("line {}: {line}\n  subrosa:    {found}\n  cargo: {expected}", at + 1))
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // Cargo extends the original entries when both tables hold the feature. Neither list is empty.
    let merged = r#"{"name":"x","vers":"1.0.0","deps":[],"cksum":"x","features":{"f":["a"]},"features2":{"f":["b"]}}"#;
    assert_eq!(
        index::read(merged.as_bytes()).map(|record| record.features),
        Some(vec![("f".into(), vec!["a".into(), "b".into()])])
    );
}

/// Contract: a file that Cargo keeps of a sparse index gives its ETag and the bytes that the registry served. Another
/// format and a file that ends early give nothing, because a file with fewer versions hides the newest ones. One cut
/// looks whole: after a line. So `sr` reads these files only while no Cargo writes them. Oracle: `SummariesCache` of the
/// pinned Cargo (`sources/registry/index/cache.rs`), read by hand.
#[test]
fn a_file_that_cargo_keeps_gives_whole_lines() {
    let file = b"\x03\x02\0\0\0etag: \"a1\"\x000.1.0\0{\"vers\":\"0.1.0\"}\x000.1.1\0{\"vers\":\"0.1.1\"}\0";
    let (tag, cached) = index::kept(file).unwrap();
    assert_eq!(tag, "\"a1\"");
    assert!(
        cached
            .rows()
            .eq([br#"{"vers":"0.1.0"}"#.as_slice(), br#"{"vers":"0.1.1"}"#])
    );
    let whole: Vec<usize> = (0..file.len())
        .filter(|&end| index::kept(&file[..end]).is_some())
        .collect();
    assert_eq!(whole, [39]);
    for at in [0, 1] {
        let mut newer = file.to_vec();
        newer[at] += 1;
        assert!(index::kept(&newer).is_none());
    }
}

/// Contract: `config.json` parsing matches Cargo `RegistryConfig`. Archive URLs from `dl` match Cargo
/// `crate_url`. Oracle: `RegistryConfig` of `cargo-util-schemas` (serde, kebab-case, `auth-required` with a default)
/// and `crate_url` of `cargo-util`, both at the pinned Cargo `39eba940b`, read by hand. Catches missing defaults,
/// differing `null` acceptance, duplicate fields, and trailing bytes. Catches lost template markers and incorrect
/// prefix case.
#[test]
fn a_config_json_reads_like_cargo() {
    let read = |text: &str| index::config(text.as_bytes()).map(|config| (config.dl, config.api, config.auth_required));
    let dl = |dl: &str| Some((dl.to_owned(), None, false));
    assert_eq!(
        read("{\n  \"dl\": \"https://static.crates.io/crates\",\n  \"api\": \"https://crates.io\"\n}\n"),
        Some((
            "https://static.crates.io/crates".to_owned(),
            Some("https://crates.io".to_owned()),
            false
        ))
    );
    assert_eq!(
        read(r#"{"dl":"d","auth-required":true}"#).map(|read| read.2),
        Some(true)
    );
    assert_eq!(
        read(r#"{"dl":"d","api":null,"auth_required":true,"x":{"y":[1]}}"#),
        dl("d")
    );
    for refused in [
        r#"{"api":"a"}"#,
        r#"{"dl":1}"#,
        r#"{"dl":"d","dl":"e"}"#,
        r#"{"dl":"d","auth-required":null}"#,
        r#"{"dl":"d"} {}"#,
        r#"["d"]"#,
    ] {
        assert_eq!(read(refused), None, "{refused}");
    }
    let url = |dl: &str, name: &str| {
        let config = index::Config {
            dl: dl.to_owned(),
            api: None,
            auth_required: false,
        };
        config.download(name, &Version::parse("1.0.0+b").unwrap(), "c0ffee")
    };
    assert_eq!(
        url("https://static.crates.io/crates", "Serde"),
        "https://static.crates.io/crates/Serde/1.0.0+b/download"
    );
    let template = "https://d/{prefix}/{lowerprefix}/{crate}-{version}.crate?{sha256-checksum}";
    assert_eq!(
        url(template, "Serde"),
        "https://d/Se/rd/se/rd/Serde-1.0.0+b.crate?c0ffee"
    );
    assert_eq!(url(template, "Abc"), "https://d/3/A/3/a/Abc-1.0.0+b.crate?c0ffee");
    assert_eq!(url(template, "Ab"), "https://d/2/2/Ab-1.0.0+b.crate?c0ffee");
    assert_eq!(url("https://d/{sha256-checksum}", "a"), "https://d/c0ffee");
}
