//! `cargo xtask bench`: Cargo baselines on the benchmark corpus, the
//! micro-benchmarks of `model/`, and the runtime cost bounds.
//!
//! ```text
//! cargo xtask bench cargo [--trials N] [--project NAME]... [--scenario NAME]...
//! cargo xtask bench engine <workspace>
//! cargo xtask bench build <workspace> <store> <trace>
//! cargo xtask bench rt
//! cargo xtask bench micro
//! cargo xtask bench gzip <corpus-manifest>
//! cargo xtask bench host
//! cargo xtask bench report [HOST...]
//! ```
//!
//! Baselines go to `benchmarks/raw/<host>/`:
//! - `host.json`: the machine
//! - `<project>.jsonl`: one record for each measured run, then one summary for
//!   each scenario
//! - `micro.jsonl`: the micro-benchmarks
//! - `lab.jsonl`: one record of each measure of `cargo xtask lab`, which `report` reads
//!
//! `benches/README.md` documents the corpus, the scenarios, and the warm and cold
//! states they measure. This file is their only definition.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use subrosa::{format::json::Writer, sys::process::Memory};

use crate::{
    fixtures::{self, Shape},
    run::{self, named, read, root, step, write},
};

/// A corpus project pinned to an exact upstream release.
pub(crate) struct Project {
    pub(crate) name: &'static str,
    pub(crate) url: &'static str,
    pub(crate) rev: &'static str,
    /// A file in a leaf crate (nothing depends on it) for the one-line edit.
    /// `None` keeps the project to the planning scenarios.
    pub(crate) edit: Option<&'static str>,
    /// Whether `cargo xtask bench` measures it.
    pub(crate) bench: bool,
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

/// The corpus (overview §16.2): well-known third-party projects at upstream
/// releases. It holds none of the owner's projects, so no result can favor them.
/// The oracle corpus is 24 projects and sqlx, which reads files
/// that rustc does not report. uv, bevy, wasmtime, and zed join the projects of
/// [`LARGE`] in the plan-only oracle.
pub(crate) const CORPUS: &[Project] = &[
    Project {
        name: "semver",
        url: "https://github.com/dtolnay/semver.git",
        rev: "7625c7aa3f0e8ba21e099d1765bcebcb72aa8816",
        edit: Some("src/lib.rs"),
        bench: true,
        oracle: Oracle::Out,
    },
    Project {
        name: "image",
        url: "https://github.com/image-rs/image.git",
        rev: "76e57184f22772dad1138e96954e57945406b15e",
        edit: Some("src/lib.rs"),
        bench: true,
        oracle: Oracle::Out,
    },
    Project {
        name: "serde_json",
        url: "https://github.com/serde-rs/json.git",
        rev: "de8500740cdcabffb9734f503e4889def823cf10",
        edit: Some("src/lib.rs"),
        bench: true,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "ripgrep",
        url: "https://github.com/BurntSushi/ripgrep.git",
        rev: "e89fff89ac9af12e8d4ce9d5fd07beb408ca730f",
        edit: Some("crates/core/main.rs"),
        bench: true,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "tokio",
        url: "https://github.com/tokio-rs/tokio.git",
        rev: "75fef53d0a8590c2d1dbb63672aa7b7d1ef51155",
        edit: Some("tests-integration/src/lib.rs"),
        bench: true,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "uv",
        url: "https://github.com/astral-sh/uv.git",
        rev: "46b84fd0bfec23b72f29e8e2185ba68a65052f48",
        edit: None,
        bench: true,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        name: "bevy",
        url: "https://github.com/bevyengine/bevy.git",
        rev: "b56fc29d3016e641754765244b5ba3f9cc504671",
        edit: None,
        bench: true,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        name: "wasmtime",
        url: "https://github.com/bytecodealliance/wasmtime.git",
        rev: "3c8a3e79aa3188a1a12b3aebbaa097abccceac92",
        edit: None,
        bench: true,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        name: "zed",
        url: "https://github.com/zed-industries/zed.git",
        rev: "76659a55a8c10ed355a070f8764a0b1733e3c115",
        edit: None,
        bench: true,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        name: "iggy",
        url: "https://github.com/apache/iggy.git",
        rev: "71f29618ba04917fded0ef5cd085c206fef0ee49",
        edit: None,
        bench: true,
        oracle: Oracle::Out,
    },
    Project {
        name: "serde",
        url: "https://github.com/serde-rs/serde.git",
        rev: "7fc3b4c30c94f73a96ebd1553f2b090d928fc3a8",
        edit: None,
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "clap",
        url: "https://github.com/clap-rs/clap.git",
        rev: "13f2db5072d600c11d8d6298e4e9ba53ffc6c1ab",
        edit: None,
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "hyper",
        url: "https://github.com/hyperium/hyper.git",
        rev: "7f67699ce32d717081deb7018b4da7d679277ac0",
        edit: None,
        bench: false,
        oracle: Oracle::Build(&["full"]),
    },
    Project {
        name: "reqwest",
        url: "https://github.com/seanmonstar/reqwest.git",
        rev: "de55373434f07f42926599dbb5a88550d8e55112",
        edit: None,
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "axum",
        url: "https://github.com/tokio-rs/axum.git",
        // `main` of 2026-10-11: the workspace of the 0.8.9 release holds examples that link `libpq`.
        rev: "e57b547eb95de74b73b34719dd5926254a085634",
        edit: None,
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "rustix",
        url: "https://github.com/bytecodealliance/rustix.git",
        rev: "287214b889865d8e1406a0ee71cc409b6f6191c8",
        edit: None,
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "nix",
        url: "https://github.com/nix-rust/nix.git",
        rev: "b5933ca178802b558a667514f717a86b3a1cedcc",
        edit: None,
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "getrandom",
        url: "https://github.com/rust-random/getrandom.git",
        rev: "5e7cd5733536844a9856dc7259bd4696bbe5e3ae",
        edit: Some("src/lib.rs"),
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "cfg-if",
        url: "https://github.com/rust-lang/cfg-if.git",
        rev: "8b0a2b0fc1fa3b3741b9e72895f390cf499fe36f",
        edit: Some("src/lib.rs"),
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "thiserror",
        url: "https://github.com/dtolnay/thiserror.git",
        rev: "b1827ee06f81a7d7f954e676771e19a97f9f8e3b",
        edit: Some("tests/no-std/test.rs"),
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "darling",
        url: "https://github.com/TedDriggs/darling.git",
        rev: "6b68cbe74cf5a7684c406f09558afc854022f824",
        edit: Some("src/lib.rs"),
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "tracing",
        url: "https://github.com/tokio-rs/tracing.git",
        rev: "2d55f6faf9be83e7e4634129fb96813241aac2b8",
        edit: Some("tracing-appender/src/lib.rs"),
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "rusqlite",
        url: "https://github.com/rusqlite/rusqlite.git",
        rev: "e88f112bef7899234a497baed5cc3c3d553deeb8",
        edit: None,
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "rustls",
        url: "https://github.com/rustls/rustls.git",
        rev: "f04804fa13341a9b1dc02b5d1dd8a746f2c4b7fb",
        edit: None,
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        // The test view of the homepage card (owner, 2026-12-08): the `v/0.23.48` tag.
        name: "rustls-0.23.48",
        url: "https://github.com/rustls/rustls.git",
        rev: "caa8b108a545eebbb9e7425a501660f464389a82",
        edit: None,
        bench: false,
        oracle: Oracle::Out,
    },
    Project {
        name: "rustls-ffi",
        url: "https://github.com/rustls/rustls-ffi.git",
        rev: "c271ec5de68e37ffc367f67ca11e0bf3fd59b4bf",
        edit: None,
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "BLAKE3",
        url: "https://github.com/BLAKE3-team/BLAKE3.git",
        rev: "f3149ec5bb5449af877ba20377a11008ff499fa2",
        edit: Some("src/lib.rs"),
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "rand",
        url: "https://github.com/rust-random/rand.git",
        rev: "9e7d328f60d6372ae22927f37d1a816fc980f25e",
        edit: Some("src/lib.rs"),
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "itertools",
        url: "https://github.com/rust-itertools/itertools.git",
        rev: "37bd72aa6d58e594711d127b52418ca5e58b6091",
        edit: Some("src/lib.rs"),
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "scopeguard",
        url: "https://github.com/bluss/scopeguard.git",
        rev: "bb988222848d39b0b9037b29da3a3a1eb05ebf4b",
        edit: Some("src/lib.rs"),
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "winapi",
        url: "https://github.com/retep998/winapi-rs.git",
        rev: "796a8e6c2971dc2ff1bcff166e6671284f9b5b6b",
        edit: None,
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "rust-analyzer",
        url: "https://github.com/rust-lang/rust-analyzer.git",
        rev: "2ad81e72b7e978cb800dffe1bcce5c9f98032acf",
        edit: None,
        bench: false,
        oracle: Oracle::Build(&[]),
    },
    Project {
        name: "sqlx",
        url: "https://github.com/launchbadge/sqlx.git",
        rev: "75bc0487eb661da811bb7a3c5d158f1bd463fef4",
        edit: None,
        bench: false,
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
        edit: None,
        bench: false,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        // v0.8.0
        name: "servo",
        url: "https://github.com/servo/servo.git",
        rev: "4e136d8ef31b7c4748fbfac606ca463f3efd7537",
        edit: None,
        bench: false,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        // polkadot-stable2609-2
        name: "polkadot-sdk",
        url: "https://github.com/paritytech/polkadot-sdk.git",
        rev: "9448fe4f252936d241b8d2663506813b884f94f3",
        edit: None,
        bench: false,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        // v4.4.1
        name: "agave",
        url: "https://github.com/anza-xyz/agave.git",
        rev: "5bb304027fe1a166b02cb26dc8c161593f416fca",
        edit: None,
        bench: false,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        // v2.9.8
        name: "deno",
        url: "https://github.com/denoland/deno.git",
        rev: "fe7ed012d92c642fd8e5607ac5a45d517538b5c5",
        edit: None,
        bench: false,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        // 0.17.6
        name: "ruff",
        url: "https://github.com/astral-sh/ruff.git",
        rev: "a7ba68b4919e56b6af949a42b2da38fe4eec67a9",
        edit: None,
        bench: false,
        oracle: Oracle::Plan(&[]),
    },
    Project {
        // rs-0.55.2, the release of the Rust crates. A `py-` tag releases the Python package.
        name: "polars",
        url: "https://github.com/pola-rs/polars.git",
        rev: "d7488c71ecfbc77790292ff5b365b991c08380ce",
        edit: None,
        bench: false,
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

/// The largest generated workspace that also runs the build scenarios.
const GENERATED_BUILT: usize = 1_000;

/// Scenarios every project runs: no build.
const PLANNING: &[&str] = &["metadata", "locked-resolve"];

/// Scenarios a project with an edit file runs. `check-cold` runs once, first.
const BUILD: &[&str] = &["check-cold", "check-noop", "check-edit"];

/// The scenarios that run here only by name.
const HEAVY: &[&str] = &["second-worktree", "concurrent-5"];

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("cargo") => cargo_command(&args[1..]),
        Some("micro") => micro(),
        Some("gzip") => gzip(&args[1..]),
        Some("engine") => engine(&args[1..]),
        Some("build") => build(&args[1..]),
        Some("rt") => release(&["bench", "rt"], rt_costs),
        Some("host") => {
            print!("{}", host_json());
            Ok(())
        }
        Some("report") => report(&args[1..]),
        _ => Err(
            "usage: cargo xtask bench cargo [--trials N] [--project NAME]... [--scenario NAME]...\n       \
                  cargo xtask bench micro\n       cargo xtask bench gzip <corpus-manifest>\n       \
                  cargo xtask bench engine <workspace>\n       \
                  cargo xtask bench build <workspace> <store> <trace>\n       cargo xtask bench rt\n       \
                  cargo xtask bench host\n       cargo xtask bench report [HOST...]"
                .to_owned(),
        ),
    }
}

fn capture(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_default()
}

/// The machine, OS, power state, and toolchain, as one JSON object.
fn host_json() -> String {
    let mut w = Writer::new();
    w.object_start();
    let field = |w: &mut Writer, key: &str, value: &str| {
        w.key(key);
        w.string(value);
    };
    field(&mut w, "os", std::env::consts::OS);
    field(&mut w, "arch", std::env::consts::ARCH);
    field(&mut w, "kernel", &capture("uname", &["-sr"]));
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
    } else {
        let cpuinfo = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        let model = cpuinfo
            .lines()
            .find(|line| line.starts_with("model name"))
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

/// A short, stable name for this machine's baseline directory: the OS and the hardware model. A cloud host gives its
/// shape as its model, such as `c8i.2xlarge`, so the records of two shapes never share a directory. A host with no
/// model gives its architecture.
fn host_id() -> String {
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
    let model = if model.trim().is_empty() {
        std::env::consts::ARCH
    } else {
        &model
    };
    let cleaned: String = model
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
    run::qualified(command)
        .env("RUSTUP_TOOLCHAIN", toolchain)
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
#[derive(Clone, Copy, Debug, Default)]
struct Sample {
    wall_ns: u64,
    user_ns: Option<u64>,
    sys_ns: Option<u64>,
    /// The largest peak RSS of any single process in the run (getrusage's
    /// `ru_maxrss` for children), not the sum over processes.
    max_process_rss_bytes: Option<u64>,
    /// The peak memory of the process tree of the run, in the measure of machine admission on this host.
    /// Only `concurrent-5` measures it.
    peak_tree: Option<Memory>,
}

/// Runs `cargo args` under `/usr/bin/time` and measures wall time.
/// `/usr/bin/time` gives the CPU time summed over the process tree, and the
/// peak RSS of the largest single process. The output is discarded. A failure
/// is an error.
fn measure_cargo(dir: &Path, toolchain: &str, args: &[&str]) -> Result<Sample, String> {
    // The rustup proxy, so `plain_cargo`'s toolchain selects the project's Cargo.
    let program = "cargo";
    let time_flag = if cfg!(target_os = "macos") { "-l" } else { "-v" };
    let use_time = Path::new("/usr/bin/time").exists();
    let mut command = Command::new(if use_time { "/usr/bin/time" } else { program });
    if use_time {
        command.args([time_flag, program]);
    }
    command
        .args(args)
        .current_dir(dir)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    plain_cargo(&mut command, toolchain);
    let started = Instant::now();
    let output = command.output().map_err(|error| format!("{program}: {error}"))?;
    let wall_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        return Err(format!(
            "`{program} {}` failed in {} ({status}):\n{stderr}",
            args.join(" "),
            dir.display(),
            status = output
                .status
                .code()
                .map_or_else(|| "signal".to_owned(), |code| code.to_string())
        ));
    }
    let mut sample = Sample {
        wall_ns,
        ..Sample::default()
    };
    if use_time {
        parse_time(&stderr, &mut sample);
    }
    Ok(sample)
}

/// The environment variable that makes this program the parent of the checks of `concurrent-5`, with the toolchain as
/// its value. Its arguments are a result file, then the worktree of each check.
pub(crate) const TOGETHER: &str = "SUBROSA_BENCH_TOGETHER";

/// The parent of the checks of `concurrent-5`: starts one check in each worktree of `args` after the first, and waits
/// for each. So the checks are one process tree, and the peak of that tree is the peak of their sum. Writes the largest
/// peak RSS of one process of the checks to the result file, the first argument.
pub(crate) fn together(toolchain: &str, args: &[String]) -> Result<(), String> {
    let [out, trees @ ..] = args else {
        return Err("the parent of the checks takes a result file and each worktree".to_owned());
    };
    let checks: Vec<_> = trees
        .iter()
        .map(|tree| {
            let (tree, toolchain) = (PathBuf::from(tree), toolchain.to_owned());
            thread::spawn(move || measure_cargo(&tree, &toolchain, CHECK))
        })
        .collect();
    let mut largest = None;
    for check in checks {
        let sample = check.join().map_err(|_| "a concurrent check panicked".to_owned())??;
        largest = largest.max(sample.max_process_rss_bytes);
    }
    let text = largest.map(|bytes| bytes.to_string()).unwrap_or_default();
    fs::write(out, text).map_err(|error| format!("{out}: {error}"))
}

/// `12.34` seconds as nanoseconds, exactly, without going through a float.
fn seconds(text: &str) -> Option<u64> {
    let text = text.trim();
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let digits: String = fraction.chars().chain(std::iter::repeat('0')).take(9).collect();
    whole
        .parse::<u64>()
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(digits.parse().ok()?)
}

/// Reads BSD `time -l` or GNU `time -v` output.
fn parse_time(text: &str, sample: &mut Sample) {
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_suffix("maximum resident set size") {
            sample.max_process_rss_bytes = rest.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("Maximum resident set size (kbytes):") {
            sample.max_process_rss_bytes = rest.trim().parse::<u64>().ok().map(|kb| kb * 1024);
        } else if let Some(rest) = line.strip_prefix("User time (seconds):") {
            sample.user_ns = seconds(rest);
        } else if let Some(rest) = line.strip_prefix("System time (seconds):") {
            sample.sys_ns = seconds(rest);
        } else if line.ends_with(" sys") && line.contains(" real ") {
            // BSD: "   12.34 real    40.00 user     3.21 sys"
            let words: Vec<&str> = line.split_whitespace().collect();
            if let [_, "real", user, "user", sys, "sys"] = words.as_slice() {
                sample.user_ns = seconds(user);
                sample.sys_ns = seconds(sys);
            }
        }
    }
}

struct Options {
    trials: usize,
    projects: Vec<String>,
    /// Empty: each project runs its own scenarios.
    scenarios: Vec<String>,
}

impl Options {
    /// Reads `[--trials N] [--project NAME]... [--scenario NAME]...`. No
    /// project means all projects. One trial by default (CONTRIBUTING.md, Long
    /// gates). The readiness campaign of v0.1 repeats the bench with `--trials`.
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut options = Options {
            trials: 1,
            projects: Vec::new(),
            scenarios: Vec::new(),
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut value = || args.next().cloned().ok_or_else(|| format!("{arg} needs a value"));
            match arg.as_str() {
                "--trials" => options.trials = value()?.parse().map_err(|_| "--trials takes a number".to_owned())?,
                "--project" => options.projects.push(value()?),
                "--scenario" => options.scenarios.push(value()?),
                other => return Err(format!("unknown bench argument `{other}`")),
            }
        }
        let all: Vec<String> = CORPUS
            .iter()
            .filter(|project| project.bench)
            .map(|project| project.name.to_owned())
            .chain(GENERATED.iter().map(|shape| shape.name()))
            .collect();
        for project in &options.projects {
            if !all.contains(project) {
                return Err(format!("unknown project `{project}`; the corpus is {}", all.join(", ")));
            }
        }
        if options.projects.is_empty() {
            options.projects = all;
        }
        let known: Vec<&str> = PLANNING.iter().chain(BUILD).chain(HEAVY).copied().collect();
        for scenario in &options.scenarios {
            if !known.contains(&scenario.as_str()) {
                return Err(format!(
                    "unknown scenario `{scenario}`; scenarios are {}",
                    known.join(", ")
                ));
            }
        }
        Ok(options)
    }
}

fn cargo_command(args: &[String]) -> Result<(), String> {
    let options = Options::parse(args)?;
    let out = baseline_dir()?;
    for name in &options.projects {
        let (rev, edit, builds) = match CORPUS.iter().find(|project| project.name == name) {
            Some(project) => (project.rev, project.edit.map(str::to_owned), project.edit.is_some()),
            None => {
                let members = generated_members(name);
                (
                    "generated",
                    Some(format!("crates/m{:05}/src/lib.rs", members - 1)),
                    members <= GENERATED_BUILT,
                )
            }
        };
        let scenarios: Vec<String> = if options.scenarios.is_empty() {
            let build: &[&str] = if builds { BUILD } else { &[] };
            PLANNING
                .iter()
                .chain(build)
                .map(|scenario| (*scenario).to_owned())
                .collect()
        } else {
            options.scenarios.clone()
        };
        if edit.is_none() && scenarios.iter().any(|scenario| scenario == "check-edit") {
            return Err(format!("`{name}` has no edit file, so it cannot run `check-edit`"));
        }
        let (dir, toolchain) = prepare(name)?;
        eprintln!("── {name}: toolchain {toolchain}");
        let records = bench_project(name, &dir, &toolchain, edit.as_deref(), options.trials, &scenarios);
        // The build output is large and no later run reuses it.
        fs::remove_dir_all(dir.join("target")).unwrap_or_default();
        let lines = project_report(name, rev, &toolchain, &records?, &scenarios);
        let path = out.join(format!("{name}.jsonl"));
        write(&path, lines)?;
        eprintln!("   wrote {}", path.display());
    }
    Ok(())
}

/// A project's `.jsonl`: every run record, then one summary per scenario.
fn project_report(name: &str, rev: &str, toolchain: &str, records: &[Record], scenarios: &[String]) -> String {
    let mut lines = String::new();
    for record in records {
        lines.push_str(&record.json(name, rev, toolchain));
    }
    for scenario in scenarios {
        let samples: Vec<Sample> = records
            .iter()
            .filter(|r| &r.scenario == scenario)
            .map(|r| r.sample)
            .collect();
        lines.push_str(&summary(name, rev, scenario, &samples));
    }
    lines
}

fn generated_members(name: &str) -> usize {
    GENERATED
        .iter()
        .find(|shape| shape.name() == name)
        .map_or(1, |shape| shape.members)
}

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

struct Record {
    scenario: String,
    trial: usize,
    sample: Sample,
}

impl Record {
    fn json(&self, project: &str, rev: &str, toolchain: &str) -> String {
        let mut w = Writer::new();
        w.object_start();
        w.key("type");
        w.string("run");
        w.key("tool");
        w.string("cargo");
        w.key("project");
        w.string(project);
        w.key("rev");
        w.string(rev);
        w.key("toolchain");
        w.string(toolchain);
        w.key("scenario");
        w.string(&self.scenario);
        w.key("trial");
        w.u64(self.trial as u64);
        sample_fields(&mut w, &self.sample);
        w.object_end();
        let mut text = w.finish();
        text.push('\n');
        text
    }
}

fn sample_fields(w: &mut Writer, sample: &Sample) {
    w.key("wall_ns");
    w.u64(sample.wall_ns);
    for (key, value) in [
        ("user_ns", sample.user_ns),
        ("sys_ns", sample.sys_ns),
        ("max_process_rss_bytes", sample.max_process_rss_bytes),
    ] {
        w.key(key);
        match value {
            Some(value) => w.u64(value),
            None => w.null(),
        }
    }
    tree_fields(w, sample.peak_tree);
    // To count file operations needs dtrace or fs_usage (root) on macOS, and
    // strace on Linux. A run without privileges cannot use them yet.
    w.key("file_ops");
    w.null();
}

/// The peak of the process tree of a run, `peak_tree_bytes`, and the name of its measure on this host, `tree_measure`.
fn tree_fields(w: &mut Writer, tree: Option<Memory>) {
    w.key("peak_tree_bytes");
    match tree {
        Some(memory) => w.u64(memory.peak),
        None => w.null(),
    }
    w.key("tree_measure");
    match tree {
        Some(memory) => w.string(memory.measure.name()),
        None => w.null(),
    }
}

/// Median, spread, and tail for one scenario's wall times.
fn summary(project: &str, rev: &str, scenario: &str, samples: &[Sample]) -> String {
    let mut walls: Vec<u64> = samples.iter().map(|sample| sample.wall_ns).collect();
    walls.sort_unstable();
    let percentile = |p: usize| {
        walls
            .get(((walls.len().saturating_sub(1)) * p).div_ceil(100))
            .copied()
            .unwrap_or(0)
    };
    let median = percentile(50);
    let mut deviations: Vec<u64> = walls.iter().map(|&wall| wall.abs_diff(median)).collect();
    deviations.sort_unstable();
    let mad = deviations.get(deviations.len() / 2).copied().unwrap_or(0);
    let max_process_rss = samples.iter().filter_map(|sample| sample.max_process_rss_bytes).max();
    let peak_tree = samples
        .iter()
        .filter_map(|sample| sample.peak_tree)
        .max_by_key(|memory| memory.peak);
    let mut w = Writer::new();
    w.object_start();
    w.key("type");
    w.string("summary");
    w.key("tool");
    w.string("cargo");
    w.key("project");
    w.string(project);
    w.key("rev");
    w.string(rev);
    w.key("scenario");
    w.string(scenario);
    w.key("trials");
    w.u64(walls.len() as u64);
    for (key, value) in [
        ("min_ns", walls.first().copied().unwrap_or(0)),
        ("median_ns", median),
        ("p90_ns", percentile(90)),
        ("max_ns", walls.last().copied().unwrap_or(0)),
        ("mad_ns", mad),
    ] {
        w.key(key);
        w.u64(value);
    }
    w.key("max_process_rss_bytes");
    match max_process_rss {
        Some(value) => w.u64(value),
        None => w.null(),
    }
    tree_fields(&mut w, peak_tree);
    w.object_end();
    let mut text = w.finish();
    text.push('\n');
    text
}

const CHECK: &[&str] = &[
    "check",
    "--workspace",
    "--all-targets",
    "--locked",
    "--offline",
    "--quiet",
];

/// Runs `check-cold` once, first, because it removes the build output the
/// other scenarios share. Then runs each other scenario `trials` times. The
/// order rotates by one each trial, so drift (thermal state, caches) spreads
/// across scenarios.
fn bench_project(
    name: &str,
    dir: &Path,
    toolchain: &str,
    edit: Option<&str>,
    trials: usize,
    scenarios: &[String],
) -> Result<Vec<Record>, String> {
    let mut records = Vec::new();
    let mut measure = |scenario: &String, trial: usize, of: usize| -> Result<(), String> {
        eprintln!("── {name}: {scenario} (trial {}/{of})", trial + 1);
        let sample = scenario_run(scenario, dir, toolchain, edit, trial)?;
        eprintln!("   {:.2}s", sample.wall_ns as f64 / 1e9);
        records.push(Record {
            scenario: scenario.clone(),
            trial,
            sample,
        });
        Ok(())
    };
    let (cold, rotated): (Vec<&String>, Vec<&String>) =
        scenarios.iter().partition(|scenario| *scenario == "check-cold");
    for scenario in cold {
        measure(scenario, 0, 1)?;
    }
    for trial in 0..trials {
        for offset in 0..rotated.len() {
            measure(rotated[(trial + offset) % rotated.len()], trial, trials)?;
        }
    }
    Ok(records)
}

/// One scenario: establish its starting state (not timed), then time it.
fn scenario_run(
    scenario: &str,
    dir: &Path,
    toolchain: &str,
    edit: Option<&str>,
    trial: usize,
) -> Result<Sample, String> {
    let cargo = |dir: &Path, args: &[&str]| measure_cargo(dir, toolchain, args);
    match scenario {
        // Warm registry, no build needed.
        "metadata" => cargo(dir, &["metadata", "--format-version", "1", "--locked", "--offline"]),
        "locked-resolve" => cargo(dir, &["fetch", "--locked", "--offline"]),
        // Cold: no build output. The registry is warm.
        "check-cold" => {
            cargo(dir, &["clean", "--quiet"])?;
            cargo(dir, CHECK)
        }
        // Warm: the same check just succeeded.
        "check-noop" => {
            cargo(dir, CHECK)?;
            cargo(dir, CHECK)
        }
        // Warm, then one real code change in a leaf crate.
        "check-edit" => {
            let path = dir.join(edit.ok_or("no edit file")?);
            let original = read(&path)?;
            cargo(dir, CHECK)?;
            let edited = format!("{original}\nconst _: u32 = {trial};\n");
            write(&path, edited)?;
            let sample = cargo(dir, CHECK);
            write(&path, original)?;
            sample
        }
        // A new worktree of the same revision, with its own empty target
        // directory. The first worktree is built, and the registry is warm.
        "second-worktree" => {
            cargo(dir, CHECK)?;
            with_trees(dir, 1, Checkout::Worktree, |trees| cargo(&trees[0], CHECK))
        }
        // Five new worktrees checking at once, as five agents would. The checks run as one process tree under one
        // parent ([`together`]), and `sys::process` measures that tree as machine admission does. So its peak is the
        // peak of the sum of the five checks.
        "concurrent-5" => with_trees(dir, 5, Checkout::Worktree, |trees| {
            let out = dir.with_extension("together");
            let program = std::env::current_exe().map_err(|error| error.to_string())?;
            let mut parent = Command::new(program);
            parent.arg(&out).args(trees).env(TOGETHER, toolchain);
            let cost = crate::lab::timed(&parent, crate::lab::BUILD)?;
            let largest = read(&out)?;
            fs::remove_file(&out).map_err(named(&out))?;
            Ok(Sample {
                wall_ns: u64::try_from(Duration::from_secs_f64(cost.wall).as_nanos()).unwrap_or(u64::MAX),
                user_ns: None,
                sys_ns: None,
                max_process_rss_bytes: largest.parse().ok(),
                peak_tree: Some(cost.memory),
            })
        }),
        other => Err(format!("unknown scenario `{other}`")),
    }
}

/// How a trial checks out each tree of a corpus checkout.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Checkout {
    /// A worktree, whose Git directory is inside that of the corpus checkout.
    Worktree,
    /// A clone with its own Git directory. Blaze runs no Git command whose Git directory is outside its tree, so a
    /// build script that runs `git` fails in a worktree under Blaze.
    Clone,
}

/// Runs `body` in new trees on the corpus volume. Each process reserves its own parent directory.
pub(crate) fn with_trees<T>(
    dir: &Path,
    count: usize,
    checkout: Checkout,
    body: impl FnOnce(&[PathBuf]) -> Result<T, String>,
) -> Result<T, String> {
    trees(dir, count, false, checkout, body)
}

/// Retains the registered worktrees of a failed trial when its evidence requires them.
pub(crate) fn trial_worktrees<T>(
    dir: &Path,
    count: usize,
    keep_failed: bool,
    body: impl FnOnce(&[PathBuf]) -> Result<T, String>,
) -> Result<T, String> {
    trees(dir, count, keep_failed, Checkout::Worktree, body)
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
fn trees<T>(
    dir: &Path,
    count: usize,
    keep_failed: bool,
    checkout: Checkout,
    body: impl FnOnce(&[PathBuf]) -> Result<T, String>,
) -> Result<T, String> {
    let parent = reserve_trees(dir)?;
    let mut trees = Vec::with_capacity(count);
    let result = (|| {
        let lock = dir.join("Cargo.lock");
        let head = run::output(run::git(dir).args(["rev-parse", "HEAD"]))?;
        for n in 0..count {
            let tree = parent.join(n.to_string());
            match checkout {
                Checkout::Worktree => run::output(
                    run::git(dir)
                        .args(["worktree", "add", "-q", "--detach"])
                        .arg(&tree)
                        .arg(&head),
                )?,
                Checkout::Clone => {
                    run::output(run::git(dir).args(["clone", "-q", "--no-checkout", "."]).arg(&tree))?;
                    run::output(run::git(&tree).args(["checkout", "-q", "--detach", &head]))?
                }
            };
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
    for tree in trees.iter().filter(|_| checkout == Checkout::Worktree) {
        // A benchmark edits its own worktrees. Git removes only worktrees that this run registered.
        let removed = run::output(run::git(dir).args(["worktree", "remove", "--force"]).arg(tree)).map(drop);
        cleanup = cleanup.and(removed);
    }
    let cleanup = cleanup.and_then(|()| {
        // A clone, complete or not, is only files in the reserved directory.
        let removed = if trees.len() == count || checkout == Checkout::Clone {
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
    let reserved = with_trees(&project, 1, Checkout::Worktree, |trees| {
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

/// The report marks a wall ratio inside the A/A range and a CPU control with changing counters as inconclusive.
/// The A/A ratios are 0.95 and 1.05. The comparison gives 1.01. Both CPU pairs give 1 with different sources.
#[test]
fn a_report_marks_variation_and_a_change_of_cpu_counter_inconclusive() {
    const NAME: &str = "bench::a_report_marks_variation_and_a_change_of_cpu_counter_inconclusive";
    const ROLE: &str = "SR_TEST_LAB_REPORT";
    if std::env::var_os(ROLE).is_some() {
        run(&["report".into(), "fixture".into()]).unwrap();
        return;
    }
    let dir = crate::scratch::Scratch::new("lab-report").unwrap();
    let turn = |wall, cpu: &str| {
        format!(
            r#"{{"base":{{"wall_ns":{wall},"cpu_ns":10,"cpu_counter":"waited-children"}},"sr":{{"wall_ns":100,"cpu_ns":10,"cpu_counter":"{cpu}"}}}}"#
        )
    };
    let a = turn(95, "waited-children");
    let b = turn(105, "waited-children");
    let c = turn(101, "waited-children");
    let d = turn(101, "cgroup-cpu-stat");
    let fields = r#""type":"measure","revision":"candidate","resource_scope":"workload","measure":"build""#;
    let candidate = "a".repeat(64);
    let binary = format!(r#""binaries_blake3":{{"sr":"{candidate}"}}"#);
    let identity = format!(r#""binaries_blake3":{{"sr":"{candidate}","against":"{candidate}"}}"#);
    let rows = [
        format!(r#"{{{fields},{identity},"mode":"equal work","base":"base","floor":null,"turns":[{a},{b}]}}"#),
        format!(r#"{{{fields},{binary},"mode":"equal work","base":"cargo","floor":1,"turns":[{c},{c}]}}"#),
        format!(
            r#"{{{fields},{binary},"mode":"observer control","base":"collector off","floor":null,"turns":[{c},{d}]}}"#
        ),
    ];
    write(dir.join("fixture/lab.jsonl"), rows.join("\n")).unwrap();
    let printed = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--nocapture"])
        .env(ROLE, "1")
        .env("SUBROSA_BENCH_BASELINES", dir.as_os_str())
        .output()
        .unwrap();
    assert!(printed.status.success(), "{}", String::from_utf8_lossy(&printed.stderr));
    let table = String::from_utf8(printed.stdout).unwrap();
    assert!(
        table
            .lines()
            .any(|line| line
                == "| build | cargo | 2 | 1.010 (1.010 to 1.010) | 1.000 (1.000 to 1.000) | 1 | inconclusive |"),
        "{table}"
    );
    assert!(
        table
            .lines()
            .any(|line| line
                == "| build | collector off | 2 | 1.010 (1.010 to 1.010) | - | - | inconclusive at 1% CPU |"),
        "{table}"
    );
}

/// `cargo xtask bench report [HOST...]`: the tables of the daily workflows from the records of `cargo xtask lab` in
/// `benchmarks/raw/<host>/lab.jsonl`, for each named host, or else for each host with records. For each host it keeps
/// the last record of each measure, base tool, and mode, and prints a Markdown table of each mode: equal work, with the
/// floor and the verdict of each gate, then the own defaults of the base tools, then the bytes of each workload.
///
/// A verdict compares the median of the ratios of the wall times of the turns with the floor. `pass`: the median
/// reaches the floor. `inconclusive`: the floor is 1, and the median lies inside the range of the ratios of the A/A
/// run of that measure on that host. The BLAKE3 digests of both binaries identify each A/A comparison.
/// `miss`: each other gate below its floor. A number with no floor is `published`. The geometric mean of the median
/// ratios of the gates of each base tool closes each table. It never replaces the gate of a measure.
fn report(hosts: &[String]) -> Result<(), String> {
    use crate::oracle::Json;
    let baselines = baselines();
    let hosts: Vec<String> = if hosts.is_empty() {
        let mut found: Vec<String> = (fs::read_dir(&baselines).map_err(named(&baselines))?)
            .flatten()
            .filter(|entry| entry.path().join("lab.jsonl").is_file())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        found.sort();
        found
    } else {
        hosts.to_vec()
    };
    for host in &hosts {
        let path = baselines.join(host).join("lab.jsonl");
        let text = read(&path)?;
        let mut candidates = std::collections::BTreeMap::new();
        for line in text.lines() {
            let record = Json::parse(line).map_err(named(&path))?;
            if record.get("mode").text() == "diagnostic trace"
                || record
                    .get("command")
                    .text()
                    .split_ascii_whitespace()
                    .any(|arg| arg == "--trace")
            {
                continue;
            }
            let binaries = record.get("binaries_blake3");
            let comparator = binaries.get("against").text();
            let key = [
                record.get("mode").text(),
                record.get("type").text(),
                record.get("measure").text(),
                record.get("base").text(),
                comparator,
            ]
            .map(str::to_owned);
            candidates
                .entry((
                    record.get("revision").text().to_owned(),
                    binaries.get("sr").text().to_owned(),
                ))
                .or_insert_with(std::collections::BTreeMap::new)
                .insert(key, record);
        }
        for ((revision, binary), records) in candidates {
            if revision.len() == 40 && revision.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                println!("## {host} at [{revision}](https://github.com/rebasedinc/subrosa/commit/{revision})\n");
            } else {
                println!("## {host} at `{revision}`\n");
            }
            if !binary.is_empty() {
                println!("Candidate binary (BLAKE3) `{binary}`\n");
            }
            println!("[Raw trials](<./{host}/lab.jsonl>)\n");
            report_candidate(&records);
        }
    }
    Ok(())
}

fn report_candidate(last: &std::collections::BTreeMap<[String; 5], crate::oracle::Json>) {
    use crate::{lab, oracle::Json};
    let ratios = |record: &Json, key: &str| -> Vec<f64> {
        let turns = record.get("turns").items();
        if key == "cpu_ns" && record.get("resource_scope").text() == "workload" {
            let sources = cpu_counter(turns, "base").zip(cpu_counter(turns, "sr"));
            if !sources.is_some_and(|(base, sr)| base == sr || record.get("mode").text() == "observer control") {
                return Vec::new();
            }
        }
        turns
            .iter()
            .filter_map(|turn| {
                let (base, sr) = (turn.get("base").get(key), turn.get("sr").get(key));
                match (base, sr) {
                    (Json::Number(a), Json::Number(b)) if *a > 0 && *b > 0 => Some(*a as f64 / *b as f64),
                    _ => None,
                }
            })
            .collect()
    };
    let label = |record: &Json| {
        let base = record.get("base").text();
        match record.get("binaries_blake3").get("against").text().get(..12) {
            Some(digest) if base == "base" => format!("base `{digest}`"),
            _ => base.to_owned(),
        }
    };
    let mut versions: Vec<&str> = (last.values())
        .flat_map(|record| match record.get("versions") {
            Json::Object(members) => members.iter().map(|(_, line)| line.text()).collect(),
            _ => Vec::new(),
        })
        .collect();
    versions.sort_unstable();
    versions.dedup();
    for line in versions {
        println!("- {line}");
    }
    println!();
    for mode in ["equal work", "own defaults", "observer control"] {
        let measures: Vec<&Json> = (last.iter())
            .filter(|(key, _)| key[0] == mode && key[1] == "measure")
            .map(|(_, record)| record)
            .collect();
        if measures.is_empty() {
            continue;
        }
        // The range of the ratios of the A/A run of each measure.
        let noise: std::collections::BTreeMap<&str, (f64, f64)> = (measures.iter())
            .filter(|record| {
                let binaries = record.get("binaries_blake3");
                let sr = binaries.get("sr").text();
                record.get("base").text() == "base" && !sr.is_empty() && binaries.get("against").text() == sr
            })
            .filter_map(|record| {
                let wall = ratios(record, "wall_ns");
                let least = wall.iter().copied().reduce(f64::min)?;
                Some((
                    record.get("measure").text(),
                    (least, wall.iter().copied().fold(least, f64::max)),
                ))
            })
            .collect();
        println!("### {mode}\n");
        println!("| Measure | Against | Turns | Wall ratio | CPU ratio | Floor | Verdict |");
        println!("| --- | --- | --- | --- | --- | --- | --- |");
        let mut gates: std::collections::BTreeMap<String, Vec<f64>> = std::collections::BTreeMap::new();
        for &record in &measures {
            let (what, base) = (record.get("measure").text(), label(record));
            let (wall, cpu) = (ratios(record, "wall_ns"), ratios(record, "cpu_ns"));
            if wall.is_empty() {
                continue;
            }
            let median = lab::median(wall.clone());
            let floor = record.get("floor");
            let verdict = if mode == "observer control" {
                if cpu.len() == record.get("turns").items().len()
                    && cpu.len() >= 2
                    && cpu.iter().all(|ratio| (1.0 / 1.01..=1.01).contains(ratio))
                {
                    "within 1% CPU in these trials"
                } else {
                    "inconclusive at 1% CPU"
                }
            } else if floor.is_null() {
                "published"
            } else {
                let floor = floor.number() as f64;
                gates.entry(base.clone()).or_default().push(median);
                if floor <= 1.0
                    && noise
                        .get(what)
                        .is_some_and(|&(least, most)| (least..=most).contains(&median))
                {
                    "inconclusive"
                } else if median >= floor {
                    "pass"
                } else {
                    "miss"
                }
            };
            let cpu = if cpu.is_empty() || cpu.len() != wall.len() {
                "-".to_owned()
            } else {
                lab::spread(cpu, "")
            };
            let floor = if floor.is_null() {
                "-".to_owned()
            } else {
                floor.number().to_string()
            };
            println!(
                "| {what} | {base} | {} | {} | {cpu} | {floor} | {verdict} |",
                wall.len(),
                lab::spread(wall, "")
            );
        }
        println!();
        for (base, medians) in gates {
            let mean = (medians.iter().map(|median| median.ln()).sum::<f64>() / medians.len() as f64).exp();
            println!(
                "Geometric mean of the median wall ratios of the gates against {base}: {mean:.3} ({} gates)",
                medians.len()
            );
        }
        println!();
        let measured: Vec<_> = measures
            .iter()
            .filter(|record| record.get("resource_scope").text() == "workload")
            .collect();
        if !measured.is_empty() {
            println!(
                "| Measure | Against | Tool | Trials | CPU seconds, median (range) | Peak MiB, median (range) | Memory measure |"
            );
            println!("| --- | --- | --- | --- | --- | --- | --- |");
            for record in measured {
                let base = label(record);
                let turns = record.get("turns").items();
                for (arm, label) in [
                    ("base", base.as_str()),
                    (
                        "sr",
                        if mode == "observer control" {
                            "collector on"
                        } else {
                            "sr"
                        },
                    ),
                ] {
                    let (cpu, peak, method) = resource_cells(turns, arm);
                    println!(
                        "| {} | {base} | {label} | {} | {cpu} | {peak} | {method} |",
                        record.get("measure").text(),
                        turns.len()
                    );
                }
            }
            println!();
        }
    }
    let disks: Vec<&Json> = (last.iter())
        .filter(|(key, _)| key[1] == "disk")
        .map(|(_, record)| record)
        .collect();
    if !disks.is_empty() {
        println!("### Bytes\n");
        println!("| Workload | Mode | Against | Logical, against / sr | Allocated, against / sr | Floor | Verdict |");
        println!("| --- | --- | --- | --- | --- | --- | --- |");
        for record in disks {
            let bytes = |key: &str| record.get(key).number() as f64;
            let (logical, allocated) = (
                bytes("base_logical") / bytes("sr_logical"),
                bytes("base_allocated") / bytes("sr_allocated"),
            );
            let floor = record.get("floor");
            let (floor, verdict) = if floor.is_null() {
                ("-".to_owned(), "published")
            } else {
                let verdict = if allocated >= floor.number() as f64 {
                    "pass"
                } else {
                    "miss"
                };
                (floor.number().to_string(), verdict)
            };
            println!(
                "| {} | {} | {} | {logical:.3} | {allocated:.3} | {floor} | {verdict} |",
                record.get("measure").text(),
                record.get("mode").text(),
                record.get("base").text()
            );
        }
        println!();
    }
}

fn cpu_counter<'a>(turns: &'a [crate::oracle::Json], arm: &str) -> Option<&'a str> {
    crate::lab::same_counter(turns.iter().map(|turn| turn.get(arm).get("cpu_counter").text()))
}

/// Absolute costs of one tool. A missing turn or a change of memory method gives no aggregate.
fn resource_cells(turns: &[crate::oracle::Json], arm: &str) -> (String, String, String) {
    use crate::oracle::Json;
    let spread = |key: &str, divisor: f64| {
        let values: Option<Vec<_>> = turns
            .iter()
            .map(|turn| match turn.get(arm).get(key) {
                Json::Number(value) if *value != u64::MAX => Some(*value as f64 / divisor),
                _ => None,
            })
            .collect();
        values
            .filter(|v| !v.is_empty())
            .map_or_else(|| "unavailable".to_owned(), |values| crate::lab::spread(values, ""))
    };
    let cpu = match cpu_counter(turns, arm) {
        Some(counter) => format!("{} ({counter})", spread("cpu_ns", 1e9)),
        None => "unavailable".to_owned(),
    };
    let method = |turn: &Json| {
        let cost = turn.get(arm);
        let name = cost.get("memory").text();
        match (name, cost.get("sample_interval_ns")) {
            ("darwin-physical-footprint-sample" | "linux-anonymous-shared-swap-sample", Json::Number(ns))
                if *ns > 0 =>
            {
                Some(format!("{name}, {} ms", *ns as f64 / 1e6))
            }
            ("cgroup-charged-kernel" | "job-committed-kernel", _) => Some(name.to_owned()),
            _ => None,
        }
    };
    let measure = turns
        .first()
        .and_then(method)
        .filter(|first| turns.iter().all(|turn| method(turn).as_ref() == Some(first)));
    match measure {
        Some(measure) => (cpu, spread("peak_bytes", 1024.0 * 1024.0), measure),
        None => (cpu, "unavailable".to_owned(), "—".to_owned()),
    }
}

/// Compresses each archive of a pinned path list, with file reads, inflate, and hashes outside timing.
/// Retains one archive, its tar, and its compressed bytes. Writes each sample as JSON Lines to stdout.
fn gzip(args: &[String]) -> Result<(), String> {
    let [manifest] = args else {
        return Err("usage: cargo xtask bench gzip <corpus-manifest>".to_owned());
    };
    release(&["bench", "gzip", manifest], || {
        let paths = read(manifest)?;
        if paths.lines().next().is_none() {
            return Err("the corpus manifest names no archive".to_owned());
        }
        for path in paths.lines() {
            let archive = fs::read(path).map_err(|error| format!("{path}: {error}"))?;
            let mut tar = Vec::new();
            {
                let mut reader = subrosa::format::gzip::Reader::default();
                reader
                    .read(&archive, &mut |bytes| {
                        tar.extend_from_slice(bytes);
                        std::ops::ControlFlow::Continue(())
                    })
                    .and_then(|()| reader.finish())
                    .map_err(|error| format!("{path}: {}", error.rule))?;
            }
            let source = subrosa::digest::Sha256::of(&archive).to_string();
            let input = subrosa::digest::Sha256::of(&tar).to_string();
            let compress = subrosa::format::gzip::compress as fn(&[u8]) -> Vec<u8>;
            let compress = std::hint::black_box(compress);
            let start = Instant::now();
            let compressed = compress(&tar);
            let nanos = start.elapsed().as_nanos();
            let mut row = Writer::new();
            row.object_start();
            for (key, value) in [
                ("type", "gzip"),
                ("file", path),
                ("source", source.as_str()),
                ("input", input.as_str()),
                ("output", &subrosa::digest::Sha256::of(&compressed).to_string()),
            ] {
                row.key(key);
                row.string(value);
            }
            for (key, value) in [
                ("tar_bytes", u64::try_from(tar.len()).unwrap_or(u64::MAX)),
                ("source_bytes", u64::try_from(archive.len()).unwrap_or(u64::MAX)),
                ("compressed_bytes", u64::try_from(compressed.len()).unwrap_or(u64::MAX)),
                ("wall_ns", u64::try_from(nanos).unwrap_or(u64::MAX)),
            ] {
                row.key(key);
                row.u64(value);
            }
            row.object_end();
            println!("{}", row.finish());
        }
        Ok(())
    })
}

/// Runs `benches/model.rs` on the pinned toolchain and records its JSON
/// lines.
fn micro() -> Result<(), String> {
    let rustc = run::RustcVersion::query()?;
    let commit = rustc
        .field("commit-hash")
        .ok_or("rustc -vV did not report a commit hash")?;
    let output = run::cargo(&["bench", "--quiet", "--locked", "--bench", "model"])
        .env("SUBROSA_BENCH_RUSTC", commit)
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err("the model micro-benchmarks failed".to_owned());
    }
    let out = baseline_dir()?;
    write(out.join("micro.jsonl"), &output.stdout)?;
    print!("{}", String::from_utf8_lossy(&output.stdout));
    Ok(())
}

/// Measures one or five operations on one root, including poll and cancellation latency.
fn engine(args: &[String]) -> Result<(), String> {
    let [workspace] = args else {
        return Err("usage: cargo xtask bench engine <workspace>".to_owned());
    };
    release(&["bench", "engine", workspace], || {
        let store = std::env::temp_dir().join(format!("sr-engine-bench-{}", std::process::id()));
        fs::create_dir(&store).map_err(named(&store))?;
        let result = engine_samples(Path::new(workspace), &store);
        let cleanup = fs::remove_dir_all(&store).map_err(named(&store));
        result.and(cleanup)
    })
}

/// One release build. The caller controls the store state and reads process CPU from the trace and the announced PID.
fn build(args: &[String]) -> Result<(), String> {
    use subrosa::{ops::query, sys::rt::Runtime};

    let [workspace, store, trace] = args else {
        return Err("usage: cargo xtask bench build <workspace> <store> <trace>".to_owned());
    };
    release(&["bench", "build", workspace, store, trace], || {
        println!("{{\"process\":{}}}", std::process::id());
        let env = subrosa::engine::inputs::Variables::of_process();
        let counts = Arc::default();
        let set = [("store".to_owned(), store.clone())];
        let request = query::Request {
            start: Path::new(workspace),
            env: &env,
            set: &set,
            explain: false,
            counts: &counts,
            locked: false,
            held: None,
        };
        let started = Instant::now();
        let ran = Runtime::new()
            .map_err(|error| error.to_string())?
            .run(async |context| {
                context
                    .start_trace(Path::new(trace))
                    .map_err(|error| error.to_string())?;
                let answer = query::execute(
                    context,
                    &request,
                    (&Default::default(), None),
                    subrosa::toolchain::Mode::Build,
                    false,
                    None,
                )
                .await;
                if let Some(error) = context.end_trace() {
                    return Err(error.to_string());
                }
                let build = answer.result.map_err(|errors| format!("{errors:?}"))?;
                if let Err(errors) = build.outcome {
                    return Err(format!("{errors:?}\n{:?}", build.report.rendered));
                }
                Ok(build.report.ran)
            })?;
        let mut row = Writer::new();
        row.object_start();
        for (name, value) in [
            (
                "wall_ns",
                u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
            ),
            ("actions", u64::try_from(ran).unwrap_or(u64::MAX)),
            ("statted", counts.statted()),
            ("read", counts.read()),
        ] {
            row.key(name);
            row.u64(value);
        }
        row.object_end();
        println!("{}", row.finish());
        Ok(())
    })
}

/// Runs `measure` in a release build: a debug xtask runs `cargo xtask <args>` again in release.
pub(crate) fn release(args: &[&str], measure: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    if !cfg!(debug_assertions) {
        return measure();
    }
    let mut command = run::cargo(&["run", "--quiet", "--locked", "--release", "--package", "xtask", "--"]);
    let status = command.args(args).status().map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "{} failed",
            args.iter().take(2).copied().collect::<Vec<_>>().join(" ")
        ))
    }
}

/// The runtime cost bounds. Each runtime adapter meets them on each native lane.
const RT_BOUNDS: [(&str, u64); 5] = [
    ("start_ns", 500_000),
    ("yield_ns", 20_000),
    ("round_trip_ns", 20_000),
    ("wake_p99_ns", 50_000),
    ("idle_polls", 2),
];

/// Measures the bounded runtime costs, prints them as one JSON line, and fails on a missed bound.
/// Start: a new runtime and an empty root. Yield: the median mean of 15 runs of 2000 yields. Round trip: the median
/// compute job that does nothing. Wake: the 99th percentile from a job's end to its root's resumption. Idle: the
/// polls of a root that waits 200 ms for one job.
fn rt_costs() -> Result<(), String> {
    use std::future::{Future, poll_fn};

    use subrosa::sys::rt::{self, Runtime};

    let nanos = |elapsed: Duration| u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
    let mut starts = Vec::new();
    for _ in 0..201 {
        let started = Instant::now();
        Runtime::new().map_err(|error| error.to_string())?.run(async |_| ());
        starts.push(nanos(started.elapsed()));
    }
    let runtime = Runtime::new().map_err(|error| error.to_string())?;
    let (yields, trips, mut wakes, idle_polls) = runtime.run(async |context| {
        let mut yields = Vec::new();
        for _ in 0..15 {
            let started = Instant::now();
            for _ in 0..2000 {
                rt::yield_now().await;
            }
            yields.push(nanos(started.elapsed()) / 2000);
        }
        let mut trips = Vec::new();
        let mut wakes = Vec::new();
        for _ in 0..2001 {
            let started = Instant::now();
            context.compute(|| ()).await;
            trips.push(nanos(started.elapsed()));
            let ended = context.compute(Instant::now).await;
            wakes.push(nanos(ended.elapsed()));
        }
        let mut wait = Box::pin(context.compute(|| thread::sleep(Duration::from_millis(200))));
        let mut polls = 0;
        poll_fn(|cx| {
            polls += 1;
            wait.as_mut().poll(cx)
        })
        .await;
        (yields, trips, wakes, polls)
    });
    let median = |mut samples: Vec<u64>| {
        samples.sort_unstable();
        samples[samples.len() / 2]
    };
    wakes.sort_unstable();
    let costs = [
        median(starts),
        median(yields),
        median(trips),
        wakes[wakes.len() * 99 / 100],
        idle_polls,
    ];
    let mut w = Writer::new();
    w.object_start();
    let mut missed = Vec::new();
    for ((key, bound), cost) in RT_BOUNDS.into_iter().zip(costs) {
        w.key(key);
        w.u64(cost);
        if cost > bound {
            missed.push(format!("{key} {cost} > {bound}"));
        }
    }
    w.object_end();
    println!("{}", w.finish());
    if missed.is_empty() {
        Ok(())
    } else {
        Err(format!("runtime cost bounds missed: {}", missed.join(", ")))
    }
}

fn engine_samples(workspace: &Path, store: &Path) -> Result<(), String> {
    let env = Default::default();
    let set = [("store".to_owned(), store.display().to_string())];
    let counts = std::sync::Arc::default();
    let request = subrosa::ops::query::Request {
        start: workspace,
        env: &env,
        set: &set,
        explain: false,
        counts: &counts,
        locked: false,
        held: None,
    };
    let mut expected = None;
    for width in [1, 5] {
        for mode in ["cold", "warm", "cancel"] {
            for trial in 0..3 {
                if mode == "cold" {
                    match fs::remove_dir_all(store.join("state")) {
                        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.to_string()),
                        _ => {}
                    }
                }
                let cancel_after = if mode == "cancel" { 16 << (4 * trial) } else { 0 };
                let sample = engine_sample(&request, width, cancel_after)?;
                if let Some(identity) = sample.identity {
                    if expected.is_some_and(|expected| expected != identity) {
                        return Err("operation identities differ".to_owned());
                    }
                    expected = Some(identity);
                }
                let mut w = Writer::new();
                w.object_start();
                w.key("mode");
                w.string(mode);
                for (key, value) in [
                    ("operations", width as u64),
                    ("trial", trial),
                    ("cancelled", sample.cancelled),
                    ("cancel_after_polls", cancel_after),
                ] {
                    w.key(key);
                    w.u64(value);
                }
                for (key, value) in ["wall_ns", "max_poll_ns", "cancel_ns", "cleanup_ns"]
                    .into_iter()
                    .zip(sample.times)
                {
                    w.key(key);
                    w.u64(value.as_nanos().try_into().unwrap_or(u64::MAX));
                }
                w.key("identity");
                match sample.identity {
                    Some(identity) => w.string(&identity.to_string()),
                    None => w.null(),
                }
                w.object_end();
                println!("{}", w.finish());
            }
        }
    }
    Ok(())
}

struct EngineSample {
    times: [Duration; 4],
    cancelled: u64,
    identity: Option<subrosa::digest::B3>,
}

fn engine_sample(
    request: &subrosa::ops::query::Request<'_>,
    width: usize,
    cancel_after: u64,
) -> Result<EngineSample, String> {
    use std::{
        future::{Future, poll_fn},
        task::Poll,
    };
    use subrosa::{ops::query, sys::rt::Runtime};

    let started = Instant::now();
    let runtime = Runtime::new().map_err(|error| error.to_string())?;
    let (answers, max_poll, cancellation, cancelled, ended) = runtime.run(async |context| {
        let mut tasks: Vec<_> = (0..width)
            .map(|_| Some(Box::pin(query::declared(context, request, None))))
            .collect();
        let mut answers = Vec::with_capacity(width);
        let mut max_poll = Duration::ZERO;
        let mut polls = 0;
        let mut cancellation = Duration::ZERO;
        let mut cancelled = 0;
        poll_fn(|cx| {
            polls += 1;
            for task in &mut tasks {
                if let Some(future) = task {
                    let before = Instant::now();
                    let result = future.as_mut().poll(cx);
                    max_poll = max_poll.max(before.elapsed());
                    if let Poll::Ready(answer) = result {
                        *task = None;
                        answers.push(answer);
                    }
                }
            }
            if cancel_after != 0 && polls == cancel_after {
                let before = Instant::now();
                for task in &mut tasks {
                    if task.take().is_some() {
                        cancelled += 1;
                    }
                }
                cancellation = before.elapsed();
            }
            if tasks.iter().all(Option::is_none) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        (answers, max_poll, cancellation, cancelled, Instant::now())
    });
    // `run` returns after each job of a dropped operation.
    let cleanup = ended.elapsed();
    let mut identity = None;
    for answer in answers {
        let answer = answer.result.map_err(|errors| format!("{errors:?}"))?;
        if identity.is_some_and(|previous| previous != answer.identity) {
            return Err("operation identities differ".to_owned());
        }
        identity = Some(answer.identity);
    }
    Ok(EngineSample {
        times: [started.elapsed(), max_poll, cancellation, cleanup],
        cancelled,
        identity,
    })
}
