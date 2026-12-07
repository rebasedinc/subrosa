use super::{Archive, Archives, Capabilities, component};
use crate::format::{semver::Version, toml};

/// An installed toolchain retains its origin, its archive identity, and the SHA-256 of the channel manifest of its
/// components, which keys their view, in engine state. Catches a missing installed-origin or installed-basis tag, and a
/// lost manifest. Oracle: the tagged fields and counted strings in the literal state record.
#[test]
fn an_installed_toolchain_retains_its_state_identity() {
    use super::{Basis, Decoder, Identity, Origin, Persist, Toolchain};
    use crate::digest::Sha256;

    let bytes = [
        &b"\x01\x06stable\x05rustc\x07sysroot\x07verbose\x00"[..],
        &[1; 32],
        &b"\x061.78.0\x04host\x01\x00\x01"[..],
        &[2; 32],
    ]
    .concat();
    let restored = Toolchain::decode(&mut Decoder::new(&bytes)).unwrap();
    assert_eq!(restored.origin, Origin::Installed("stable".to_owned()));
    assert_eq!(
        restored.identity,
        Identity {
            verbose: "verbose".to_owned(),
            basis: Basis::Installed(Sha256::from_bytes([1; 32])),
        }
    );
    assert_eq!(
        (restored.release, restored.host),
        (Version::new(1, 78, 0), "host".to_owned())
    );
    let capabilities: Vec<_> = restored
        .capabilities
        .each()
        .filter_map(|(name, has)| has.then_some(name))
        .collect();
    assert_eq!(capabilities, ["json-artifacts"]);
    assert_eq!(restored.manifest, Some(Sha256::from_bytes([2; 32])));
}

/// Contract: a change is in a toolchain when its release cycle is older. In the same
/// cycle, a beta or stable release has it, and a nightly has it when its commit date is after the merge date. A
/// nightly capability needs the nightly channel, and a component one needs the component for the host. `lld` needs
/// `ld.lld` in `gcc-ld`, and `lld-link` needs `lld-link`. Catches merge-day nightlies counting the change and betas
/// missing their cycle. Catches nightly flags on stable releases, other-host components, and `lld` or `lld-link` from
/// incorrect wrappers. Oracle: the table of the toolchain rules, applied by hand.
#[test]
fn capabilities_follow_the_release_the_commit_date_and_the_components() {
    let components = "rust-src\nrustc-dev-x86_64-unknown-test\nrustc-codegen-cranelift-preview-x86_64-unknown-test\n";
    let has = |release: &str, date: Option<&str>, components: &str| -> Vec<&str> {
        let release = Version::parse(release).unwrap();
        let capabilities = Capabilities::of(&release, date, "x86_64-unknown-test", (components, &[]));
        capabilities
            .each()
            .filter(|&(_, has)| has)
            .map(|(name, _)| name)
            .collect()
    };
    let old_nightly = [
        "json-artifacts",
        "unused-externs",
        "threads",
        "private-deps",
        "debuginfo-compression",
    ];
    assert_eq!(has("1.78.0", None, ""), ["json-artifacts"]);
    assert_eq!(
        has("1.79.0-beta.1", None, ""),
        ["json-artifacts", "check-cfg", "unused-externs-silent"]
    );
    // `unused-externs-silent` merged on 2024-04-15, a day before `check-cfg`.
    assert_eq!(
        has("1.79.0-nightly", Some("2024-04-16"), ""),
        [&old_nightly[..], &["unused-externs-silent", "remap-cwd-prefix"]].concat()
    );
    assert_eq!(
        has("1.79.0-nightly", None, ""),
        [&old_nightly[..], &["remap-cwd-prefix"]].concat()
    );
    assert_eq!(
        has("1.79.0-nightly", Some("2024-04-17"), ""),
        [
            "json-artifacts",
            "check-cfg",
            "unused-externs",
            "threads",
            "private-deps",
            "debuginfo-compression",
            "unused-externs-silent",
            "remap-cwd-prefix"
        ]
    );
    assert_eq!(
        has("1.101.0", None, components),
        [
            "json-artifacts",
            "check-cfg",
            "target-modifiers",
            "rustc-dev",
            "unused-externs-silent",
            "test-runtool",
            "embed-metadata"
        ]
    );
    assert_eq!(
        has("1.101.0-dev", None, components),
        [
            "json-artifacts",
            "check-cfg",
            "unused-externs",
            "threads",
            "cranelift",
            "private-deps",
            "hint-mostly-unused",
            "debuginfo-compression",
            "target-modifiers",
            "rustc-dev",
            "unused-externs-silent",
            "test-runtool",
            "remap-cwd-prefix"
        ]
    );
    assert_eq!(
        has("1.101.0", None, "rustc-dev-aarch64-apple-darwin\n"),
        [
            "json-artifacts",
            "check-cfg",
            "target-modifiers",
            "unused-externs-silent",
            "test-runtool",
            "embed-metadata"
        ]
    );
    let supports = |date| has("1.101.0-nightly", Some(date), "").contains(&"embed-metadata");
    assert_eq!([supports("2026-10-19"), supports("2026-10-20")], [false, true]);
    let release = Version::parse("1.101.0").unwrap();
    let wrappers = |names: &[&str]| -> Vec<&str> {
        (Capabilities::of(&release, None, "x86_64-unknown-test", ("", names)).each())
            .filter(|&(_, has)| has)
            .map(|(name, _)| name)
            .collect()
    };
    assert_eq!(
        wrappers(&["ld64.lld", "wasm-ld"]),
        [
            "json-artifacts",
            "check-cfg",
            "target-modifiers",
            "unused-externs-silent",
            "test-runtool",
            "embed-metadata"
        ]
    );
    assert_eq!(
        wrappers(&["ld.lld"]),
        [
            "json-artifacts",
            "check-cfg",
            "target-modifiers",
            "lld",
            "unused-externs-silent",
            "test-runtool",
            "embed-metadata"
        ]
    );
    assert_eq!(
        wrappers(&["lld-link.exe"]),
        [
            "json-artifacts",
            "check-cfg",
            "target-modifiers",
            "lld-link",
            "unused-externs-silent",
            "test-runtool",
            "embed-metadata"
        ]
    );
}

/// Contract (the channel manifest of the Rust dist, as rustup reads it): the archives of a component for a target come
/// from `pkg.<name>.target.<target>`, through `renames`. They are its `url` and `hash`, and its `xz_url` and `xz_hash`.
/// A target that the manifest lacks or marks unavailable has none, and a hash that is not hex fails. The ID of a
/// component names its package after `renames`, its target, and its gzip archive. Catches a reader that skips
/// `renames`, swaps the gzip and the xz archive, or reads an unavailable target, and an ID of the xz archive. It also
/// catches a hash that no download can match. Oracle: the manifest of 1.99.1, and `shasum -a 256` of each `rustc` and
/// `rust-std` archive.
#[test]
fn the_archives_of_a_component_come_from_its_target_in_the_manifest() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/channel/channel-rust-1.99.1.toml");
    let text = std::fs::read_to_string(path).unwrap();
    let document = toml::parse(text.as_bytes()).unwrap();
    let dist = "https://static.rust-lang.org/dist/2026-10-15";
    let archive = |file: &str, hash: &str| Archive {
        url: format!("{dist}/{file}"),
        hash: format!("sha256:{hash}").parse().unwrap(),
    };
    let both = |name: &str, gzip: &str, xz: &str| Archives {
        gzip: archive(&format!("{name}.tar.gz"), gzip),
        xz: Some(archive(&format!("{name}.tar.xz"), xz)),
    };
    let cases = [
        (
            ("rustc", "aarch64-apple-darwin"),
            Some(both(
                "rustc-1.99.1-aarch64-apple-darwin",
                "cc998c1dc8df006106472357aa87838b2da3f7b25446b98a94cfd58796cb0610",
                "23948a0a9c162fd2952defb3fb0462c44e8fcfd1a4ab8a274a1e1bdb2cf810a3",
            )),
        ),
        (
            ("rust-std", "x86_64-unknown-linux-gnu"),
            Some(both(
                "rust-std-1.99.1-x86_64-unknown-linux-gnu",
                "d1290c05994a59c029e562cb75be1bddc6fb11a4c501e1b7b0f61d119c6cbb12",
                "109b074225bf5b9ea3820890876bfdf4ed161adbfaf94b2b4b5984c85ee5d958",
            )),
        ),
        (
            ("clippy", "aarch64-apple-darwin"),
            Some(both(
                "clippy-1.99.1-aarch64-apple-darwin",
                "bf568a9d158bdb25fed5b8512475133b77bb856bf62ed7653819c4ec133680cc",
                "c463f31831196702fc544900a0dc4c1837905327507fbec751fe46e59ca098bf",
            )),
        ),
        (
            ("rust-src", "*"),
            Some(both(
                "rust-src-1.99.1",
                "b0d6d3a7e46a97adfe6488f8b60c04c019566b8363eeb6ffb32c6cf63609071d",
                "e485a88c45db546b73571df7bebfcb4454ba4fb552c492e25fc5b00eeb5bf22d",
            )),
        ),
        (("enzyme-preview", "aarch64-apple-darwin"), None),
        (("rust-std", "x86_64-pc-windows-msvc"), None),
        (("miri", "aarch64-apple-darwin"), None),
    ];
    for ((name, target), expected) in cases {
        let found = component(&document, name, target).unwrap();
        assert_eq!(found.map(|found| found.archives), expected, "{name} for {target}");
    }
    let ids = [
        ("rustc", "aarch64-apple-darwin"),
        ("clippy", "aarch64-apple-darwin"),
        ("rust-src", "*"),
    ]
    .map(|(name, target)| component(&document, name, target).unwrap().unwrap().id());
    assert_eq!(
        ids,
        [
            "rustc-aarch64-apple-darwin-cc998c1dc8df006106472357aa87838b",
            "clippy-preview-aarch64-apple-darwin-bf568a9d158bdb25fed5b8512475133b",
            "rust-src-b0d6d3a7e46a97adfe6488f8b60c04c0"
        ]
    );
    let broken = text.replace("hash = \"cc998c1d", "hash = \"CC998C1D");
    let document = toml::parse(broken.as_bytes()).unwrap();
    assert_eq!(
        component(&document, "rustc", "aarch64-apple-darwin"),
        Err("`pkg.rustc.target.aarch64-apple-darwin.hash` is not 64 lowercase hex digits".to_owned())
    );
}

/// Contract: a predicate of rustversion holds as rustversion 1.0 decides it: a channel by the
/// prerelease of the release (none is stable, `beta.<n>` is beta, and each other is nightly), `stable(<release>)` on one
/// stable release, a patch alone where it names one, and `since` and `before` on the minor and the patch of any channel.
/// A date bounds a nightly by the date of its `rustc --version`: `nightly(<date>)` on that date, `since(<date>)` on it
/// or later, also on a development compiler, and `before(<date>)` before it, also on a stable or a beta compiler. A
/// date that rustversion refuses is no predicate. Catches a nightly that `stable` takes, a `stable(1.88)` that holds on
/// 1.88 of a nightly, a `since` that holds below its release, a date compared on a stable compiler, a development
/// compiler that a date keeps out, and a month 13. Oracle: rustversion 1.0.23 (`src/expr.rs`, `src/bound.rs`,
/// `src/date.rs`, and `src/release.rs`), by hand.
#[test]
fn a_predicate_of_rustversion_holds_as_rustversion_decides_it() {
    let release = |text: &str| Version::parse(text).unwrap();
    let (nightly, dated) = ("1.101.0-nightly", Some("2026-01-01"));
    let cases = [
        ("stable", "1.99.1", None, Some(true)),
        ("stable", nightly, dated, Some(false)),
        ("nightly", nightly, dated, Some(true)),
        ("nightly", "1.101.0-dev", None, Some(true)),
        ("beta", "1.100.0-beta.3", None, Some(true)),
        ("stable(1.99)", "1.99.1", None, Some(true)),
        ("stable(1.99.0)", "1.99.1", None, Some(false)),
        ("stable(1.88)", "1.88.0-nightly", dated, Some(false)),
        ("since(1.99)", "1.99.0-nightly", dated, Some(true)),
        ("since(1.99.2)", "1.99.1", None, Some(false)),
        ("before(1.100)", "1.99.1", None, Some(true)),
        ("nightly(2026-01-01)", nightly, dated, Some(true)),
        ("nightly(2026-01-02)", nightly, dated, Some(false)),
        ("nightly(2026-01-01)", "1.101.0-dev", None, Some(false)),
        ("nightly(2026-01-01)", "1.99.1", None, Some(false)),
        ("since(2025-12-31)", nightly, dated, Some(true)),
        ("since(2026-01-01)", nightly, dated, Some(true)),
        ("since(2026-01-02)", nightly, dated, Some(false)),
        ("since(2026-01-02)", "1.101.0-dev", None, Some(true)),
        ("since(2025-12-31)", "1.100.0-beta.3", None, Some(false)),
        ("before(2026-01-02)", nightly, dated, Some(true)),
        ("before(2026-01-01)", nightly, dated, Some(false)),
        ("before(2025-12-31)", "1.99.1", None, Some(true)),
        ("before(2025-12-31)", "1.101.0-dev", None, Some(false)),
        ("nightly(2026-13-01)", nightly, dated, None),
        ("stable(2.0)", "1.99.1", None, None),
    ];
    let found: Vec<_> = (cases.iter())
        .map(|&(atom, text, date, _)| (atom, text, date, super::rustversion(atom, &release(text), date)))
        .collect();
    assert_eq!(found, cases.to_vec());
}
