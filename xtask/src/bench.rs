//! Pinned release workloads and independent compatibility projects.

use crate::{
    fixtures::{self, Shape},
    run::{self, named, root, step, write},
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use subrosa::format::json::Writer;

/// A project's build, independent check, two source changes and resource estimates.
pub(crate) struct Scope {
    /// Release comparisons can advance while the compatibility and regression controls keep their revision.
    pub(crate) revision: Option<&'static str>,
    pub(crate) compiler: &'static str,
    pub(crate) lock: &'static str,
    pub(crate) product: &'static str,
    pub(crate) packages: &'static str,
    pub(crate) features: &'static str,
    pub(crate) test: [&'static str; 3],
    pub(crate) leaf: &'static str,
    pub(crate) deep: &'static str,
    pub(crate) dependency: &'static str,
    pub(crate) update: &'static str,
    pub(crate) minutes: u64,
    pub(crate) gib: u64,
}

/// A corpus project pinned to an exact upstream release.
pub(crate) struct Project {
    pub(crate) name: &'static str,
    pub(crate) url: &'static str,
    pub(crate) rev: &'static str,
    pub(crate) scope: Option<Scope>,
    pub(crate) oracle: Oracle,
}

/// What `cargo xtask oracle` compares in a project, with the features that both tools enable in it.
#[derive(Clone, Copy)]
pub(crate) enum Oracle {
    /// Nothing: the oracle leaves the project out.
    Out,
    /// The builds and the test outcomes (`--corpus`).
    Build(&'static [&'static str]),
    /// Only the plans (`--plan-only --large`): a build of the project is too large for the oracle.
    Plan(&'static [&'static str]),
}

/// The corpus (overview §16.2) pins third-party releases and the revision of the hd-lang regression.
pub(crate) const CORPUS: &[Project] = &[
    Project {
        name: "rscrypto",
        url: "https://github.com/loadingalias/rscrypto.git",
        rev: "4b1899d17821da07a2866510036fe57e3a820e89",
        scope: Some(Scope {
            revision: None,
            compiler: "nightly-2026-10-24",
            lock: "sha256:7abb501d65c5a523c5bcce27e0bf8874ef241d72bc11a7540bb2c83a1f1bb091",
            product: "rscrypto_rustls",
            packages: "*",
            features: "rscrypto/blake3",
            test: ["rscrypto", "blake3_official_vectors", "blake3_official_test_vectors"],
            leaf: "rscrypto-rustls/src/lib.rs",
            deep: "src/lib.rs",
            dependency: "rscrypto",
            update: "1.0.26",
            minutes: 8,
            gib: 10,
        }),
        oracle: Oracle::Out,
    },
    Project {
        name: "bun",
        url: "https://github.com/oven-sh/bun.git",
        rev: "b3072c3a40d5169b12617042107c0fdf6bab10b1",
        scope: Some(Scope {
            revision: None,
            compiler: "nightly-2026-11-14",
            lock: "sha256:52c0aea382039a5f655f346805136ef27697d87d2cc95e7affb69c1f33e8d9ad",
            product: "bun_hpack",
            packages: "*",
            features: "",
            test: ["bun_hpack", "codec", "*"],
            leaf: "src/hpack/lib.rs",
            deep: "src/wyhash/lib.rs",
            dependency: "bun_wyhash",
            update: "1.0.27",
            minutes: 18,
            gib: 24,
        }),
        oracle: Oracle::Out,
    },
    Project {
        name: "oxc",
        url: "https://github.com/oxc-project/oxc.git",
        rev: "d2db46c830012d53dc7c1e8c0814d62049d4a3b8",
        scope: Some(Scope {
            revision: Some("fb1f146b8c52beeda053eca28fc0cf0fb48b7c9d"),
            compiler: "1.100.1",
            lock: "sha256:0590c9212c8ce56cbba3a972dc8577313ec8967c1a038e42f7ca7a9a180cf95d",
            product: "oxc",
            packages: "oxc",
            features: "transformer,codegen,semantic",
            test: ["oxc_parser", "lib", "test::parse_expression_rejects_trailing_tokens"],
            leaf: "crates/oxc/src/lib.rs",
            deep: "crates/oxc_span/src/lib.rs",
            dependency: "oxc_span",
            update: "1.0.27",
            minutes: 8,
            gib: 9,
        }),
        oracle: Oracle::Out,
    },
    Project {
        name: "helix",
        url: "https://github.com/helix-editor/helix.git",
        rev: "ffcec2edeb996a0169ca50e5d3e707cf1a1fb4b4",
        scope: Some(Scope {
            revision: None,
            compiler: "1.90.0",
            lock: "sha256:53f4bb5a5f653dbaf8ed6fb5223e83e51b659e8fc6120bcba861e29a0aadf29b",
            product: "hx",
            packages: "helix-term helix-core",
            features: "",
            test: [
                "helix-core",
                "lib",
                "selection::test::test_create_normalizes_and_merges",
            ],
            leaf: "helix-term/src/main.rs",
            deep: "helix-core/src/lib.rs",
            dependency: "helix_core",
            update: "1.0.24",
            minutes: 10,
            gib: 12,
        }),
        oracle: Oracle::Out,
    },
    Project {
        name: "semver",
        url: "https://github.com/dtolnay/semver.git",
        rev: "7625c7aa3f0e8ba21e099d1765bcebcb72aa8816",
        scope: None,
        oracle: Oracle::Out,
    },
    Project {
        name: "serde_json",
        url: "https://github.com/serde-rs/json.git",
        rev: "de8500740cdcabffb9734f503e4889def823cf10",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "ripgrep",
        url: "https://github.com/BurntSushi/ripgrep.git",
        rev: "e89fff89ac9af12e8d4ce9d5fd07beb408ca730f",
        scope: Some(Scope {
            revision: Some("669cb4c755db20b26c3af3d923c042ae224c7496"),
            compiler: "",
            lock: "sha256:c3820624f7e8529f472fe650727f198cc740b56a6198c9498f08855b6280baf2",
            product: "rg",
            packages: "ripgrep",
            features: "",
            test: ["ripgrep", "integration", "feature::f1_sjis"],
            leaf: "crates/core/main.rs",
            deep: "crates/grep/src/lib.rs",
            dependency: "grep",
            update: "1.0.26",
            minutes: 3,
            gib: 3,
        }),
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "tokio",
        url: "https://github.com/tokio-rs/tokio.git",
        rev: "75fef53d0a8590c2d1dbb63672aa7b7d1ef51155",
        scope: Some(Scope {
            revision: Some("6eb667dfcfb290b906e40949bb2eccf27a6212fc"),
            compiler: "",
            lock: "sha256:3a08281c974ee51a496f7470e68db2598d762d5198cd544926ebb9f20bfe42d3",
            product: "tokio_stream",
            packages: "tokio tokio-stream",
            features: "tokio/full",
            test: ["tokio", "tcp_echo", "echo_server"],
            leaf: "tokio-stream/src/lib.rs",
            deep: "tokio/src/lib.rs",
            dependency: "tokio",
            update: "1.0.26",
            minutes: 4,
            gib: 5,
        }),
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "uv",
        url: "https://github.com/astral-sh/uv.git",
        rev: "46b84fd0bfec23b72f29e8e2185ba68a65052f48",
        scope: Some(Scope {
            revision: None,
            compiler: "1.99.0",
            lock: "sha256:066aaa0f8cdbec05c25d689cfb867faac6f913b42bf3b551bbf9fd701763375b",
            product: "uv",
            packages: "uv",
            features: "",
            test: ["uv-pep440", "lib", "version::tests::test_equality_and_normalization"],
            leaf: "crates/uv/src/bin/uv.rs",
            deep: "crates/uv-pep440/src/lib.rs",
            dependency: "uv_pep440",
            update: "1.0.27",
            minutes: 18,
            gib: 22,
        }),
        oracle: Oracle::Plan(&[]),
    },
    Project {
        name: "bevy",
        url: "https://github.com/bevyengine/bevy.git",
        rev: "b56fc29d3016e641754765244b5ba3f9cc504671",
        scope: Some(Scope {
            revision: None,
            compiler: "",
            lock: "sha256:9b118bf11ef4b4fde02f7199b29d954094ea30eefa02374b60f39ef4d10d0876",
            product: "bevy",
            packages: "bevy",
            features: "",
            test: ["bevy_app", "lib", "app::tests::test_update_clears_trackers_once"],
            leaf: "src/lib.rs",
            deep: "crates/bevy_internal/src/lib.rs",
            dependency: "bevy_internal",
            update: "1.0.26",
            minutes: 25,
            gib: 30,
        }),
        oracle: Oracle::Plan(&[]),
    },
    Project {
        name: "wasmtime",
        url: "https://github.com/bytecodealliance/wasmtime.git",
        rev: "3c8a3e79aa3188a1a12b3aebbaa097abccceac92",
        scope: None,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        name: "zed",
        url: "https://github.com/zed-industries/zed.git",
        rev: "76659a55a8c10ed355a070f8764a0b1733e3c115",
        scope: Some(Scope {
            revision: None,
            compiler: "1.98.1",
            lock: "sha256:f65a17082a63bc0ceadc5e56e1a83fbaeea1b399f512594fcdbe0045104ed331",
            product: "zed",
            packages: "zed",
            features: "",
            test: ["editor", "lib", "editor_tests::test_edit_events"],
            leaf: "crates/zed/src/main.rs",
            deep: "crates/rope/src/rope.rs",
            dependency: "rope",
            update: "1.0.27",
            minutes: 50,
            gib: 60,
        }),
        oracle: Oracle::Plan(&[]),
    },
    Project {
        name: "hd-lang",
        url: "https://github.com/HerringtonDarkholme/hd-lang.git",
        rev: "19b08b83dfe66303f7273a8d84056feb1f771183",
        scope: Some(Scope {
            revision: Some("39820db59ba62977047d6b2c97bc7801abb224c8"),
            compiler: "1.100.1",
            lock: "sha256:ef8b09dc0b7185fce1a8d70666e7c9a6ef46d70dceb0aa82e45582130d7d4106",
            product: "hd",
            packages: "",
            features: "",
            test: [
                "hd_command",
                "lib",
                "limit_tests::a_leading_format_flag_moves_after_the_command",
            ],
            leaf: "crates/hd_command/src/lib.rs",
            deep: "crates/hd_syntax/src/docs.rs",
            dependency: "hd_syntax",
            update: "1.0.26",
            minutes: 12,
            gib: 12,
        }),
        oracle: Oracle::Out,
    },
    Project {
        name: "serde",
        url: "https://github.com/serde-rs/serde.git",
        rev: "7fc3b4c30c94f73a96ebd1553f2b090d928fc3a8",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "clap",
        url: "https://github.com/clap-rs/clap.git",
        rev: "13f2db5072d600c11d8d6298e4e9ba53ffc6c1ab",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "hyper",
        url: "https://github.com/hyperium/hyper.git",
        rev: "7f67699ce32d717081deb7018b4da7d679277ac0",
        scope: None,
        oracle: Oracle::Build(&["full"]),
    },
    Project {
        name: "reqwest",
        url: "https://github.com/seanmonstar/reqwest.git",
        rev: "de55373434f07f42926599dbb5a88550d8e55112",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "axum",
        url: "https://github.com/tokio-rs/axum.git",
        // `main` of 2026-10-11: the workspace of the 0.8.9 release holds examples that link `libpq`.
        rev: "e57b547eb95de74b73b34719dd5926254a085634",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "rustix",
        url: "https://github.com/bytecodealliance/rustix.git",
        rev: "287214b889865d8e1406a0ee71cc409b6f6191c8",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "nix",
        url: "https://github.com/nix-rust/nix.git",
        rev: "b5933ca178802b558a667514f717a86b3a1cedcc",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "getrandom",
        url: "https://github.com/rust-random/getrandom.git",
        rev: "5e7cd5733536844a9856dc7259bd4696bbe5e3ae",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "cfg-if",
        url: "https://github.com/rust-lang/cfg-if.git",
        rev: "8b0a2b0fc1fa3b3741b9e72895f390cf499fe36f",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "thiserror",
        url: "https://github.com/dtolnay/thiserror.git",
        rev: "b1827ee06f81a7d7f954e676771e19a97f9f8e3b",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "darling",
        url: "https://github.com/TedDriggs/darling.git",
        rev: "6b68cbe74cf5a7684c406f09558afc854022f824",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "tracing",
        url: "https://github.com/tokio-rs/tracing.git",
        rev: "2d55f6faf9be83e7e4634129fb96813241aac2b8",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "rusqlite",
        url: "https://github.com/rusqlite/rusqlite.git",
        rev: "e88f112bef7899234a497baed5cc3c3d553deeb8",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "rustls",
        url: "https://github.com/rustls/rustls.git",
        rev: "f04804fa13341a9b1dc02b5d1dd8a746f2c4b7fb",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        // The test view of the homepage card (owner, 2026-12-08): the `v/0.23.48` tag.
        name: "rustls-0.23.48",
        url: "https://github.com/rustls/rustls.git",
        rev: "caa8b108a545eebbb9e7425a501660f464389a82",
        scope: None,
        oracle: Oracle::Out,
    },
    Project {
        name: "rustls-ffi",
        url: "https://github.com/rustls/rustls-ffi.git",
        rev: "c271ec5de68e37ffc367f67ca11e0bf3fd59b4bf",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "BLAKE3",
        url: "https://github.com/BLAKE3-team/BLAKE3.git",
        rev: "f3149ec5bb5449af877ba20377a11008ff499fa2",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "rand",
        url: "https://github.com/rust-random/rand.git",
        rev: "9e7d328f60d6372ae22927f37d1a816fc980f25e",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "itertools",
        url: "https://github.com/rust-itertools/itertools.git",
        rev: "37bd72aa6d58e594711d127b52418ca5e58b6091",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "scopeguard",
        url: "https://github.com/bluss/scopeguard.git",
        rev: "bb988222848d39b0b9037b29da3a3a1eb05ebf4b",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "winapi",
        url: "https://github.com/retep998/winapi-rs.git",
        rev: "796a8e6c2971dc2ff1bcff166e6671284f9b5b6b",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "rust-analyzer",
        url: "https://github.com/rust-lang/rust-analyzer.git",
        rev: "2ad81e72b7e978cb800dffe1bcce5c9f98032acf",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        // Its macros read files that rustc does not report.
        name: "sqlx",
        url: "https://github.com/launchbadge/sqlx.git",
        rev: "75bc0487eb661da811bb7a3c5d158f1bd463fef4",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        // OpenSSL, `pkg-config` and a Git submodule that the build script fetches.
        name: "git2-rs",
        url: "https://github.com/rust-lang/git2-rs.git",
        rev: "01e6cc65017dbef34141004194b5a1b277d9a8c7",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        // 0.25.0: a large C++ library, and bindgen with `libclang`.
        name: "rust-rocksdb",
        url: "https://github.com/rust-rocksdb/rust-rocksdb.git",
        rev: "46d7e4f10dd9f8dbb219893592a1cab9bdc109c6",
        scope: None,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        // 0.14.5: code that `protoc` generates. A build of the workspace needs protoc 33 on the machine.
        name: "tonic",
        url: "https://github.com/hyperium/tonic.git",
        rev: "3f7caf3171393734ef19e12d010bd9c945c9e242",
        scope: None,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        // 0.51.4: modules for Node, Python and WebAssembly beside a program.
        name: "ast-grep",
        url: "https://github.com/ast-grep/ast-grep.git",
        rev: "b4e26d34ab208745f5af446b287c6939d6c59b9c",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
    Project {
        // 0.7.9: `no_std` with a linker script that a build script writes.
        name: "cortex-m",
        url: "https://github.com/rust-embedded/cortex-m.git",
        rev: "9bbff92076e866014565628148144167deecfa24",
        scope: None,
        oracle: Oracle::Build(&[]),
    },
];

/// The projects that only the plan-only oracle takes, each at an upstream release tag. A checkout of
/// each is large, so the bench, the lab, and the snapshot of the registry leave them out.
pub(crate) const LARGE: &[Project] = &[
    Project {
        // 1.100.0: the root workspace, as Cargo plans it, not as bootstrap (`x.py`) drives it.
        name: "rust",
        url: "https://github.com/rust-lang/rust.git",
        rev: "0ef1bc386059596dada8fb65b50425aab2ea637a",
        scope: None,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        // v0.8.0
        name: "servo",
        url: "https://github.com/servo/servo.git",
        rev: "4e136d8ef31b7c4748fbfac606ca463f3efd7537",
        scope: None,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        // polkadot-stable2609-2
        name: "polkadot-sdk",
        url: "https://github.com/paritytech/polkadot-sdk.git",
        rev: "9448fe4f252936d241b8d2663506813b884f94f3",
        scope: None,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        // v4.4.1
        name: "agave",
        url: "https://github.com/anza-xyz/agave.git",
        rev: "5bb304027fe1a166b02cb26dc8c161593f416fca",
        scope: None,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        // v2.9.8
        name: "deno",
        url: "https://github.com/denoland/deno.git",
        rev: "fe7ed012d92c642fd8e5607ac5a45d517538b5c5",
        scope: None,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        // 0.17.6
        name: "ruff",
        url: "https://github.com/astral-sh/ruff.git",
        rev: "a7ba68b4919e56b6af949a42b2da38fe4eec67a9",
        scope: None,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        // rs-0.55.2, the release of the Rust crates. A `py-` tag releases the Python package.
        name: "polars",
        url: "https://github.com/pola-rs/polars.git",
        rev: "d7488c71ecfbc77790292ff5b365b991c08380ce",
        scope: None,
        oracle: Oracle::Plan(&[]),
    },
];

/// Generated workspaces in the corpus.
pub(crate) const GENERATED: &[Shape] = &[
    Shape {
        members: 100,
        fanout: 4,
        features: 3,
    },
    Shape {
        members: 1_000,
        fanout: 4,
        features: 3,
    },
    Shape {
        members: 10_000,
        fanout: 4,
        features: 3,
    },
];
fn capture(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_default()
}

/// The machine, OS, power state, and toolchain, as one JSON object.
pub(crate) fn host_json() -> String {
    let mut w = Writer::new();
    w.object_start();
    let field = |w: &mut Writer, key: &str, value: &str| {
        w.key(key);
        w.string(value);
    };
    field(&mut w, "os", std::env::consts::OS);
    field(&mut w, "arch", std::env::consts::ARCH);
    let kernel = if cfg!(windows) {
        capture("cmd", &["/c", "ver"])
    } else {
        capture("uname", &["-sr"])
    };
    field(&mut w, "kernel", &kernel);
    if cfg!(target_os = "macos") {
        field(&mut w, "cpu", &capture("sysctl", &["-n", "machdep.cpu.brand_string"]));
        field(&mut w, "model", &capture("sysctl", &["-n", "hw.model"]));
        field(&mut w, "cores", &capture("sysctl", &["-n", "hw.ncpu"]));
        field(&mut w, "memory_bytes", &capture("sysctl", &["-n", "hw.memsize"]));
        field(&mut w, "os_version", &capture("sw_vers", &["-productVersion"]));
        field(
            &mut w,
            "power",
            capture("pmset", &["-g", "batt"]).lines().next().unwrap_or_default(),
        );
    } else if cfg!(windows) {
        field(
            &mut w,
            "cpu",
            &std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default(),
        );
        field(
            &mut w,
            "cores",
            &std::env::var("NUMBER_OF_PROCESSORS").unwrap_or_default(),
        );
        let memory = capture(
            "powershell",
            &[
                "-NoProfile",
                "-Command",
                "(Get-CimInstance Win32_OperatingSystem).TotalVisibleMemorySize",
            ],
        );
        field(&mut w, "memory", &format!("{memory} KiB"));
    } else {
        let cpuinfo = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        let model = cpuinfo
            .lines()
            .find(|line| line.starts_with("model name") || line.starts_with("CPU part"))
            .and_then(|line| line.split(':').nth(1));
        field(&mut w, "cpu", model.unwrap_or_default().trim());
        field(&mut w, "cores", &capture("nproc", &[]));
        let meminfo = fs::read_to_string("/proc/meminfo").unwrap_or_default();
        field(&mut w, "memory", meminfo.lines().next().unwrap_or_default());
    }
    field(
        &mut w,
        "rustc_wrapper",
        "disabled for every measured command (RUSTC_WRAPPER and RUSTC_WORKSPACE_WRAPPER set empty)",
    );
    // The pin of this repository. Each Cargo record names the toolchain it ran
    // on.
    field(&mut w, "rustc", &run::probe("rustc", &["-vV"]).unwrap_or_default());
    field(&mut w, "cargo", &run::probe("cargo", &["-V"]).unwrap_or_default());
    w.object_end();
    let mut text = w.finish();
    text.push('\n');
    text
}

/// The hardware model of this machine. A cloud host gives its shape, such as `c8i.2xlarge`. A host with no model gives
/// its architecture.
fn model() -> String {
    let model = if cfg!(target_os = "macos") {
        capture("sysctl", &["-n", "hw.model"])
    } else if cfg!(windows) {
        // `reg query` prints `SystemProductName    REG_SZ    <model>`.
        let bios = capture(
            "reg",
            &[
                "query",
                r"HKLM\HARDWARE\DESCRIPTION\System\BIOS",
                "/v",
                "SystemProductName",
            ],
        );
        bios.split_once("REG_SZ")
            .map_or("", |(_, model)| model.trim())
            .to_owned()
    } else {
        fs::read_to_string("/sys/devices/virtual/dmi/id/product_name").unwrap_or_default()
    };
    match model.trim() {
        "" => std::env::consts::ARCH.to_owned(),
        model => model.to_owned(),
    }
}

/// A short, stable name for this machine's baseline directory: the OS and the [`model`]. So the records of two shapes
/// never share a directory.
fn host_id() -> String {
    let cleaned: String = model()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    format!("{}-{}", std::env::consts::OS, cleaned.trim_matches('-'))
}

/// Selects the project toolchain and lets Cargo read the project's compiler flags.
/// An empty wrapper disables compiler caches. The benchmark inherits no target directory.
pub(crate) fn plain_cargo<'c>(command: &'c mut Command, toolchain: &str) -> &'c mut Command {
    plain(command).env("RUSTUP_TOOLCHAIN", toolchain)
}

/// Both tools read project flags and choose jobs without ambient overrides.
pub(crate) fn plain(command: &mut Command) -> &mut Command {
    run::qualified(command)
        .env_remove("CARGO_BUILD_JOBS")
        .env_remove("RUSTFLAGS")
        .env_remove("RUSTDOCFLAGS")
        .env_remove("CARGO_BUILD_RUSTFLAGS")
        .env_remove("CARGO_BUILD_RUSTDOCFLAGS")
}

/// The baseline directory for both recording and reporting. A remote run can write directly into its collected artifacts.
fn baselines() -> PathBuf {
    root().join(
        std::env::var_os("SUBROSA_BENCH_BASELINES")
            .filter(|dir| !dir.is_empty())
            .unwrap_or_else(|| "benchmarks/raw".into()),
    )
}

/// This machine's baseline directory, with its `host.json` written.
pub(crate) fn baseline_dir() -> Result<PathBuf, String> {
    let out = baselines().join(host_id());
    write(out.join("host.json"), host_json())?;
    Ok(out)
}

/// One measured run.
/// Where corpus checkouts live: outside this repository, so Cargo never
/// sees subrosa's workspace, configuration, or toolchain file.
/// `SUBROSA_BENCH_DIR` overrides it.
pub(crate) fn bench_dir() -> PathBuf {
    std::env::var_os("SUBROSA_BENCH_DIR").map_or_else(
        || {
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .unwrap_or_default();
            PathBuf::from(home).join(".cache/subrosa-bench")
        },
        PathBuf::from,
    )
}

/// The channel a project pins in `rust-toolchain.toml` or the legacy
/// one-line `rust-toolchain`, or else this repository's.
pub(crate) fn project_toolchain(dir: &Path) -> Result<String, String> {
    if let Some(toolchain) = run::toolchain_in(dir)? {
        return Ok(toolchain.channel);
    }
    let legacy = fs::read_to_string(dir.join("rust-toolchain")).unwrap_or_default();
    match legacy.trim() {
        "" => run::pinned_toolchain().map(|toolchain| toolchain.channel),
        channel => Ok(channel.to_owned()),
    }
}

/// Prepare the tools and targets of the project before a timed command. Native checks also use Clippy.
pub(crate) fn prepare_components(name: &str, dir: &Path, channel: &str, clippy: bool) -> Result<(), String> {
    let (mut components, targets) = run::toolchain_in(dir)?
        .map(|pin| (pin.components, pin.targets))
        .unwrap_or_default();
    if clippy && !components.iter().any(|name| name == "clippy") {
        components.push("clippy".to_owned());
    }
    for (kind, names) in [("component", components), ("target", targets)] {
        if !names.is_empty() {
            let mut command = Command::new("rustup");
            command.args([kind, "add", "--toolchain", channel]).args(names);
            step(&format!("{name}: prepare {kind} for {channel}"), &mut command)?;
        }
    }
    Ok(())
}

/// Installs `toolchain` for the measures of `name` through rustup, with its minimal profile. A toolchain that rustup
/// holds stays as it is.
pub(crate) fn install(name: &str, toolchain: &str) -> Result<(), String> {
    step(&format!("{name}: install {toolchain}"), &mut installer(toolchain))
}

/// The existing minimal toolchain installation command, before environment and component selection.
pub(crate) fn installer(toolchain: &str) -> Command {
    let mut command = Command::new("rustup");
    command.args([
        "toolchain",
        "install",
        "--profile",
        "minimal",
        "--no-self-update",
        toolchain,
    ]);
    command
}

/// Checks out (or generates) a corpus project under [`bench_dir`], with its
/// toolchain installed and dependencies fetched, so no timed run touches the
/// network. Returns the directory and the toolchain every run uses: the
/// project's own pin, or else this repository's.
pub(crate) fn prepare(name: &str) -> Result<(PathBuf, String), String> {
    let dir = checkout(name)?;
    let toolchain = project_toolchain(&dir)?;
    install(name, &toolchain)?;
    let mut fetch = Command::new("cargo");
    fetch.current_dir(&dir).args(["fetch", "--locked", "--quiet"]);
    step(&format!("{name}: fetch"), plain_cargo(&mut fetch, &toolchain))?;
    Ok((dir, toolchain))
}

/// Checks out (or generates) a corpus project under [`bench_dir`] at its revision, with its `Cargo.lock`. Returns its
/// directory.
pub(crate) fn checkout(name: &str) -> Result<PathBuf, String> {
    let dir = bench_dir().join(name);
    let generated = GENERATED.iter().find(|shape| shape.name() == name);
    if let Some(shape) = generated {
        if !dir.join("Cargo.toml").exists() {
            fixtures::generate(*shape, &dir)?;
            git(&dir, &["init", "-q", "--object-format=sha1", "--initial-branch=main"])?;
            git(&dir, &["add", "-A"])?;
            git(&dir, &["commit", "-q", "-m", "fixture"])?;
        }
        if dir.join("Cargo.lock").is_file() {
            return Ok(dir);
        }
        let mut lock = Command::new("cargo");
        lock.current_dir(&dir).args(["generate-lockfile", "--offline"]);
        step(
            &format!("{name}: lock"),
            plain_cargo(&mut lock, &run::pinned_toolchain()?.channel),
        )?;
    } else {
        let project = CORPUS
            .iter()
            .chain(LARGE)
            .find(|project| project.name == name)
            .ok_or_else(|| format!("unknown corpus project `{name}`"))?;
        if !dir.join(".git").exists() {
            fs::create_dir_all(&dir).map_err(named(&dir))?;
            git(&dir, &["init", "-q", "--object-format=sha1", "--initial-branch=main"])?;
            git(&dir, &["fetch", "-q", "--depth", "1", project.url, project.rev])?;
            git(&dir, &["checkout", "-q", "--detach", "FETCH_HEAD"])?;
        }
        git(&dir, &["reset", "-q", "--hard", project.rev])?;
        let pin = root()
            .join("benches/locks")
            .join(format!("{name}-{}.lock", project.rev));
        if !pin.try_exists().map_err(named(&pin))? {
            git(&dir, &["cat-file", "-e", "HEAD:Cargo.lock"])
                .map_err(|_| format!("{name} at {} needs its lock in {}", project.rev, pin.display()))?;
            return Ok(dir);
        }
        fs::copy(&pin, dir.join("Cargo.lock")).map_err(named(&pin))?;
    }
    // Worktrees and archives of the fixture need the lock, including when upstream ignores it.
    git(&dir, &["add", "--force", "Cargo.lock"])?;
    git(&dir, &["commit", "-q", "-m", "lock"])?;
    Ok(dir)
}

pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<(), String> {
    let status = run::git(dir).args(args).status().map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("git {} failed in {}", args.join(" "), dir.display()))
    }
}

/// Reserve one of 64 directories beside the corpus. An interrupted run can leave its process ID in use.
fn reserve_trees(dir: &Path) -> Result<PathBuf, String> {
    let first = dir.with_added_extension(format!("wt-{}", std::process::id()));
    let choices =
        std::iter::once(first.clone()).chain((1..64).map(|slot| first.with_added_extension(slot.to_string())));
    for parent in choices {
        match fs::create_dir(&parent) {
            Ok(()) => return Ok(parent),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("reserve {}: {error}", parent.display())),
        }
    }
    Err(format!(
        "all 64 benchmark directories for {} are in use",
        first.display()
    ))
}

/// Runs `body` in `count` new trees of `dir` at its `HEAD`, and then removes them, apart from those of a failed trial
/// with `keep_failed`.
pub(crate) fn trial_worktrees<T>(
    dir: &Path,
    count: usize,
    keep_failed: bool,
    body: impl FnOnce(&[PathBuf]) -> Result<T, String>,
) -> Result<T, String> {
    let parent = reserve_trees(dir)?;
    let mut trees = Vec::with_capacity(count);
    let result = (|| {
        let lock = dir.join("Cargo.lock");
        let head = run::output(run::git(dir).args(["rev-parse", "HEAD"]))?;
        for n in 0..count {
            let tree = parent.join(n.to_string());

            run::output(
                run::git(dir)
                    .args(["worktree", "add", "-q", "--detach"])
                    .arg(&tree)
                    .arg(&head),
            )?;
            let copy = tree.join("Cargo.lock");
            trees.push(tree);
            if lock.is_file() && !copy.exists() {
                fs::copy(&lock, copy).map_err(named(&lock))?;
            }
        }
        body(&trees)
    })();
    if keep_failed
        && trees.len() == count
        && let Err(error) = &result
    {
        return Err(format!("{error}\nworktrees retained at {}", parent.display()));
    }
    let mut cleanup = Ok(());
    for tree in &trees {
        // A benchmark edits its own worktrees. Git removes only worktrees that this run registered.
        let removed = run::output(run::git(dir).args(["worktree", "remove", "--force"]).arg(tree)).map(drop);
        cleanup = cleanup.and(removed);
    }
    let cleanup = cleanup.and_then(|()| {
        let removed = if trees.len() == count {
            subrosa::sys::fs::remove_protected(&parent)
        } else {
            fs::remove_dir(&parent)
        };
        removed.map_err(|error| format!("remove {}: {error}", parent.display()))
    });
    match (result, cleanup) {
        (Err(error), Err(cleanup)) => Err(format!("{error}\n{cleanup}")),
        (result, cleanup) => cleanup.and(result),
    }
}

/// A benchmark removes its own reports and preserves uncommitted files in a neighboring worktree.
/// A reused process ID can also name an interrupted run. Both the neighboring edit and the interrupted report must survive.
#[test]
fn a_benchmark_preserves_a_neighboring_dirty_worktree() {
    let home = crate::scratch::Scratch::new("neighboring-tree").unwrap();
    let project = home.join("project");
    fs::create_dir(&project).unwrap();
    git(&project, &["init", "-q"]).unwrap();
    git(&project, &["commit", "--allow-empty", "-qm", "fixture"]).unwrap();
    let neighbor = home.join("project.wt1");
    run::output(run::git(&project).args(["worktree", "add", "--detach"]).arg(&neighbor)).unwrap();
    let note = neighbor.join("uncommitted");
    fs::write(&note, b"keep this edit").unwrap();
    let retained = project.with_added_extension(format!("wt-{}", std::process::id()));
    fs::create_dir(&retained).unwrap();
    let earlier = retained.join("report");
    fs::write(&earlier, b"interrupted measurement").unwrap();
    let reserved = trial_worktrees(&project, 1, false, |trees| {
        git(&trees[0], &["rev-parse", "--verify", "HEAD"])?;
        write(trees[0].with_extension("log"), b"fixture report")?;
        Ok(trees[0].parent().unwrap().to_owned())
    })
    .unwrap();
    assert_eq!(
        fs::symlink_metadata(reserved).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(fs::read(note).unwrap(), b"keep this edit");
    assert_eq!(fs::read(earlier).unwrap(), b"interrupted measurement");
}
