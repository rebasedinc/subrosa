//! `cargo xtask lab <verb> [--runs N] [--against TOOL] [--own-defaults] [--llvm] [--clients N] [--trace] [NAME...]`: the lab of
//! the daily workflows, dev-only. Runs in release mode with this checkout's release `sr`. Debug mode would
//! compare unoptimized subrosa against release Cargo.
//!
//! A measure runs a base tool and subrosa in turns, `--runs` times each (once by default). The tool that goes first
//! alternates. The base tool is Cargo, or the tool at `TOOL`, which the first line of its `--version` names:
//!
//! - Another `sr`. Two copies of one binary give an A/A run, whose range of ratios is the noise floor of
//!   `benches/README.md`. An older build gives a before-and-after measure.
//! - Mr. Boxington (`mbx`), with the arguments of Cargo, its cache in the trial, and no remote cache.
//! - Blaze compiles with its own toolchain. Each trial starts with a private home and copies of its toolchain records.
//!   Its CPU time includes the compiler. subrosa uses the matching stock nightly. Both tools take clones, not
//!   worktrees: Blaze runs no Git command whose Git directory is outside its tree.
//! - huacnlee/cargo, the fork that shares units across worktrees, with its home in the trial and no update. At equal
//!   work it builds with LLVM and one front-end thread, as stock rustc does, and with the debug information of Cargo.
//! - Mitts, with the arguments of Cargo, and its cache and its home in the trial. At equal work, the units of the
//!   workspace serve each worktree, as in subrosa. From 0.5.8, the defaults of Mitts keep them in each `target/`.
//!
//! - Forge and Flint, which the name of the executable names, with the Cargo arguments, their plugin for the
//!   toolchain of their manifest, which subrosa also takes, and their home and store in the trial. Each uses each core
//!   (`--power max`). Their code generator is their own, so each measure is a published number. `--llvm` gives them
//!   LLVM, which separates the reuse of their store from their code generator.
//!
//! `--own-defaults` gives the base tool its own defaults. Then each measure is a published number and no gate.
//!
//! A line gives the median and the range of the wall time and of the CPU time of the process tree of each tool. One
//! more line gives the median and the range of the ratio of the base tool to subrosa in each turn, for the wall time
//! and the CPU time. A ratio above 1 means that subrosa took less. Each gate compares this median with the floor of its
//! row of overview §16.2: 10 for a warm no-op, a second worktree, and a branch switch against Cargo, 2 for the bytes of
//! the state of subrosa against those of Cargo, and 1 (no slower) for each other gate. The last lines of a run give the
//! geometric mean of the median ratios of its gates, and each gate below its floor. Each run appends one record of each
//! measure to `benchmarks/raw/<host>/lab.jsonl`, and `cargo xtask bench report` writes their tables. Linux and Windows
//! also report median received bytes, opened TCP connections, and retransmitted segments. These counters cover the
//! whole host, so run the lab on a quiet host. On Linux the first line gives the CPU set of the run, which `taskset`
//! sets for each tool. Cargo is the binary of its toolchain with an empty `CARGO_HOME`, so it runs with its own
//! defaults: the sparse index, and curl with HTTP/2.
//!
//! - `fetch`: compares cold `cargo fetch --locked` with `sr fetch --locked` for corpus locks.
//!   A second pair uses Cargo's warm archive cache and a fresh subrosa store.
//!   Cargo uses an empty home. subrosa uses an empty store and a lock translated once before measurement. One
//!   more run of Cargo counts its requests and connections from the debug log of curl. The store of subrosa gives its
//!   requests: each tree is an archive, and each note an index file.
//! - `lock`: fresh locks with empty caches. Cargo resolves each workspace that `sr lock` imports as a domain. One more run
//!   of Cargo counts its requests and connections. Then each crates.io version that one lock holds and the other does
//!   not, which the readiness campaign reviews by its rule (publish age, `deny-public`, MSRV).
//! - `build` and `check`: cold, with empty caches, then a warm no-op, and a build after a one-line edit of the leaf file
//!   of the project. Cargo starts with an empty target directory, and subrosa with an empty store and no `target/`.
//!   Each tool builds each member, as the oracle compares them. `build` adds a clean rebuild after the warm no-op:
//!   `target/` goes, the store or the cache stays warm, and each tool builds again. Equal work needs equal cache state,
//!   so a clean rebuild of plain Cargo is a published number and no gate. The gate compares Cargo with sccache, whose
//!   cache a build in the same trial fills (no sccache on the `PATH`: no such measure). Its server runs each compile
//!   outside the tree of Cargo, so its CPU and memory totals are unavailable. Each measure runs in two modes, and each line names its
//!   mode. In `defaults`, each tool builds as the project says: `sr import` keeps the dependency settings of Cargo. In
//!   `optimized dependencies`, subrosa takes its native dependency defaults, and Cargo gets the same settings through
//!   overrides. Host units retain their distinct settings. Blaze takes no overrides, so it runs in `defaults` alone.
//! - `test`: the same measures for tests, with each failure reported, as subrosa does. With `cargo-nextest` on the
//!   `PATH`, Nextest is one more base tool: `cargo nextest run`, then `cargo test --doc`, because Nextest runs no
//!   doctest. Its cold measure pairs with the cold sample of subrosa of the same turn. Then a warm run of each tool with
//!   the result reuse of subrosa off (`[test] reuse = false`), and the time of each test of the warm run of Nextest.
//! - `bench` and `doc`: cold, warm, and edit, in `defaults`.
//! - `coverage`: `sr test --coverage lcov` against `cargo llvm-cov --lcov`, cold, warm, and edit, in `defaults`.
//! - `edit`: the edit loop of a corpus project with [`EDITS`] (ripgrep by default), in the defaults mode. After a cold
//!   build of each tool, each kind of edit starts with one edit of each tool that is not measured. Then come the
//!   measured turns. Each edit changes the code that the edit before it built.
//! - `worktree`: the worktree workload ([`worktree`]), against Cargo, Cargo with sccache, Mr. Boxington,
//!   huacnlee/cargo, and Mitts, with the bytes of the state of each tool.
//! - `since`: affected build packages after one edit, checked against a stock Cargo rebuild ([`since`]).
//! - `replay`: build the ten first-parent commits before a corpus release, oldest first.
//! - `observer`: the same release binary with collection off and on for a warm no-op and one or five cold clients.
//! - `agents`: `--clients` clients of each named project at once, cold ([`agents`]).
//! - `hero`: the views of the homepage card, one run of each tool ([`hero`]).
//! - `stale`: the stale-reuse corpus, whose builds read inputs that they do not declare ([`stale`]).
//! - `study [--count N]`: Cargo, Mitts, and a trial of subrosa in 12 worktrees of each of `N` top crates ([`study`]).
//! - `tls`, with no name: the handshake matrix. Measures connection and `tls::Session` handshake times for each origin.
//!   Records handshake protocol and round trips (one without HelloRetryRequest), then a download through the subrosa client.
//!   curl gives the same times beside it, over HTTP/2 when its features list it.
//! - `unpack`, without network: extracts locked crates.io archives from the `cargo fetch` cache.
//!   Host tar processes one archive at a time. subrosa uses 1, 2, 4, 8, and 16 threads, each into an empty directory.
//!   The line gives the wall time of each. On a host where each new file is slow, this is the floor of
//!   a fetch. `unpack --archives DIR` reads a fixture Cargo.lock and its archives from DIR, with no fetch.
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fmt::Write as _,
    fs,
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

use subrosa::{
    digest::{B3, Sha256},
    format::{
        json::{Event, Reader, Writer},
        lock::cargo,
        semver::Version,
    },
    source::archive::Unpack,
    sys::{
        net::{
            client::{Config, Net},
            tls::{self, Trust},
        },
        process::{self, ProcessSpec, Status},
        rt::Runtime,
    },
};

use crate::{
    bench, fixtures,
    oracle::Json,
    run::{self, named, read, root, step, write},
};

mod fresh;
mod hero;
mod replay;
mod stale;
mod study;

/// The source of crates.io in a `Cargo.lock`.
const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

/// The projects of a lab run with no name: a small lock and a large one.
const DEFAULT: &[&str] = &["ripgrep", "uv"];

const VERBS: &[&str] = &[
    "fetch",
    "fresh-tests",
    "lock",
    "build",
    "check",
    "edit",
    "test",
    "bench",
    "doc",
    "coverage",
    "worktree",
    "since",
    "agents",
    "observer",
    "capture",
    "worktree-edit",
    "tls",
    "unpack",
    "staging",
    "disk",
    "replay",
    "hero",
    "stale",
    "study",
];

/// The verbs that take `--against`.
const AGAINST: &[&str] = &[
    "build",
    "fresh-tests",
    "check",
    "edit",
    "test",
    "bench",
    "doc",
    "worktree",
    "worktree-edit",
    "agents",
    "replay",
];

const USAGE: &str = "usage: cargo xtask lab fetch|lock|build|check|edit|test|bench|doc|coverage|worktree|since|agents|tls|\
                     unpack|staging|disk|worktree-edit|replay|observer|fresh-tests|hero|stale|study [--runs N] [--against TOOL] [--own-defaults] [--llvm] [--clients N] [--profile NAME] [--trace] [NAME...]";

/// The bound of `--clients`, above the 180 clients of the largest run.
const CLIENTS: usize = 256;

/// The edits of `lab edit` in a corpus project: for each kind, its file, the line that it follows (none: the end of the
/// file), and its text, where `#` is the number of the edit. A body edit changes the code of one function. A signature
/// edit changes the public items of a library, so each crate that depends on it compiles again.
const EDITS: &[(&str, [Edit; 2])] = &[(
    "ripgrep",
    [
        (
            "body",
            "crates/core/main.rs",
            Some("    use crate::flags::{Mode, ParseResult};\n"),
            "    std::hint::black_box(#);\n",
        ),
        (
            "signature",
            "crates/searcher/src/lib.rs",
            None,
            "\n/// A lab edit.\npub fn lab_edit_#() -> u64 {\n    #\n}\n",
        ),
    ],
)];

/// One kind of edit of [`EDITS`].
type Edit = (&'static str, &'static str, Option<&'static str>, &'static str);

/// The runs of each tool in a measure with no `--runs`: one (CONTRIBUTING.md, Long gates). The readiness campaign of
/// v0.1 repeats a measure with `--runs`.
const RUNS: usize = 1;

/// The bound of one run that fetches or locks a corpus project with empty caches, so it downloads the whole graph. No
/// record gives the slowest such run, so this bound is an estimate, not a measure.
const FETCH: Duration = Duration::from_secs(30 * 60);

/// The bound of one run that builds, checks, or tests a corpus project, cold or warm, and of the build of the fact
/// driver. The slowest real run of the corpus, `sr ci` of zed on macOS, took 57 min (evidence `corpus-20261105`).
pub(crate) const BUILD: Duration = Duration::from_secs(2 * 60 * 60);

/// The modes of `build`, each with the arguments that it gives Cargo, and whether subrosa takes its native dependency
/// defaults. Those give each dependency `opt-level = 1` with line tables, and the overrides give Cargo the
/// same. The `package."*"` of Cargo also reaches the build scripts and host dependencies outside the workspace, which subrosa
/// builds at `opt-level = 0` with no debuginfo.
const MODES: [(&str, &[&str], bool); 2] = [
    ("defaults", &[], false),
    (
        "optimized dependencies",
        &[
            "--config",
            "profile.dev.package.\"*\".opt-level=1",
            "--config",
            "profile.dev.package.\"*\".debug=\"line-tables-only\"",
        ],
        true,
    ),
];

const THREADS: [usize; 5] = [1, 2, 4, 8, 16];

/// Handshake-matrix origins, each with a download: registry index, archives, Rust dist, and GitHub for git
/// resolution.
const ORIGINS: &[&str] = &[
    "https://index.crates.io/config.json",
    "https://static.crates.io/crates/serde/serde-1.0.210.crate",
    "https://static.rust-lang.org/dist/channel-rust-stable.toml.sha256",
    "https://github.com/rust-lang/cargo",
    "https://api.github.com/repos/rust-lang/cargo/commits/master",
];

/// A quick workflow takes one pair on one pinned project.
const QUICK: &[(&str, &[&str])] = &[
    ("check", &["check", "ripgrep"]),
    ("build", &["build", "ripgrep"]),
    ("edit", &["edit", "ripgrep"]),
    ("test", &["test", "semver"]),
    ("doc", &["doc", "ripgrep"]),
    ("worktree", &["worktree", "ripgrep"]),
    ("since", &["since", "ripgrep"]),
    ("coverage", &["coverage", "semver"]),
    ("lock", &["lock", "ripgrep"]),
    ("replay", &["replay", "ripgrep"]),
    ("release", &["build", "--profile", "release", "ripgrep"]),
    ("agents", &["agents", "--clients", "5", "ripgrep"]),
];

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let command: Vec<&str> = ["lab"].into_iter().chain(args.iter().map(String::as_str)).collect();
    if args.first().is_some_and(|arg| arg == "quick") {
        let [_, name] = args else {
            return Err("usage: cargo xtask lab quick --list|WORKFLOW".to_owned());
        };
        if name == "--list" {
            for (name, workflow) in QUICK {
                println!("{name}: {}", workflow.join(" "));
            }
            return Ok(());
        }
        let (_, workflow) = QUICK
            .iter()
            .find(|(case, _)| *case == name)
            .ok_or_else(|| format!("unknown quick workflow `{name}`. Run cargo xtask lab quick --list."))?;
        let args: Vec<_> = workflow.iter().map(|&arg| arg.to_owned()).collect();
        return run_lab(&args, &command, true);
    }
    run_lab(args, &command, false)
}

fn run_lab(args: &[String], command: &[&str], quick: bool) -> Result<(), String> {
    let usage = || USAGE.to_owned();
    let (verb, mut rest) = args.split_first().ok_or_else(usage)?;
    if !VERBS.contains(&verb.as_str()) {
        return Err(usage());
    }
    if verb == "staging" && !rest.is_empty() {
        return Err("usage: cargo xtask lab staging".to_owned());
    }
    if verb == "capture" {
        let [output, dir, separator, program, args @ ..] = rest else {
            return Err("usage: cargo xtask lab capture FILE DIR -- PROGRAM [ARG...]".to_owned());
        };
        if separator != "--" {
            return Err("lab capture requires -- before the program".to_owned());
        }
        return bench::release(command, || capture(Path::new(output), Path::new(dir), program, args));
    }
    if verb == "hero" {
        let views: Vec<&str> = rest.iter().map(String::as_str).collect();
        return bench::release(command, || hero::run(&views, &mut Summary::default()));
    }
    if verb == "stale" {
        if !rest.is_empty() {
            return Err("usage: cargo xtask lab stale".to_owned());
        }
        return bench::release(command, || stale::run(&mut Summary::default()).map(drop));
    }
    if verb == "study" {
        let count = match rest {
            [] => study::COUNT,
            [flag, count] if flag == "--count" => count
                .parse()
                .ok()
                .filter(|count| (1..=study::COUNT).contains(count))
                .ok_or_else(|| format!("lab study --count takes 1 to {}", study::COUNT))?,
            _ => return Err("usage: cargo xtask lab study [--count N]".to_owned()),
        };
        return bench::release(command, || study::run(count, &mut Summary::default()));
    }
    if verb == "disk" {
        let count = match rest {
            [] => 2,
            [flag, count] if flag == "--worktrees" => count
                .parse()
                .ok()
                .filter(|n| (2..=16).contains(n))
                .ok_or("lab disk --worktrees takes 2 to 16")?,
            _ => return Err("usage: cargo xtask lab disk [--worktrees N]".to_owned()),
        };
        return bench::release(command, || disk(count, &sr(&mut Summary::default())?));
    }
    let directory = match rest {
        [flag, directory] if verb == "unpack" && flag == "--archives" => Some(Path::new(directory)),
        _ => None,
    };
    let mut runs = RUNS;
    if let [flag, count, tail @ ..] = rest
        && flag == "--runs"
    {
        runs = count.parse().ok().filter(|&count| count > 0).ok_or_else(usage)?;
        rest = tail;
    }
    let mut summary = Summary {
        quick,
        ..Summary::default()
    };
    let mut base = Base::Cargo;
    if let [flag, path, tail @ ..] = rest
        && flag == "--against"
    {
        if !AGAINST.contains(&verb.as_str()) {
            return Err(format!("--against requires lab {}", AGAINST.join(", ")));
        }
        base = Base::of(Path::new(path), &mut summary)?;
        // Blaze, Forge, and Flint own the code generator, so each measure is a published number.
        summary.own = matches!(base, Base::Blaze(_) | Base::Own { .. });
        rest = tail;
    }
    if rest.first().is_some_and(|arg| arg == "--own-defaults") {
        match &mut base {
            Base::Fork { own, .. } | Base::Mitts { own, .. } => *own = true,
            Base::Mbx(_) | Base::Blaze(_) | Base::Own { .. } => {}
            Base::Cargo | Base::Sr(_) => {
                return Err(
                    "--own-defaults requires --against Mr. Boxington, Blaze, huacnlee/cargo, or Mitts".to_owned(),
                );
            }
        }
        summary.own = true;
        rest = &rest[1..];
    }
    if rest.first().is_some_and(|arg| arg == "--llvm") {
        let Base::Own { name, label, llvm, .. } = &mut base else {
            return Err("--llvm requires --against Forge or Flint".to_owned());
        };
        *llvm = true;
        *label = if *name == "forge" { "forge-llvm" } else { "flint-llvm" };
        rest = &rest[1..];
    }
    let mut clients = 1;
    if let [flag, count, tail @ ..] = rest
        && flag == "--clients"
    {
        if verb != "agents" {
            return Err("--clients requires lab agents".to_owned());
        }
        clients = (count.parse().ok())
            .filter(|count| (1..=CLIENTS).contains(count))
            .ok_or_else(|| format!("--clients takes 1 to {CLIENTS}"))?;
        rest = tail;
    }
    let profile = if let [flag, profile, tail @ ..] = rest
        && flag == "--profile"
    {
        if verb != "build" || !matches!(base, Base::Cargo | Base::Sr(_)) {
            return Err("--profile requires lab build against Cargo or sr".to_owned());
        }
        rest = tail;
        Some(profile.as_str())
    } else {
        None
    };
    let tracing = rest.first().is_some_and(|arg| arg == "--trace");
    if tracing {
        if verb != "lock" {
            return Err("--trace requires lab lock".to_owned());
        }
        rest = &rest[1..];
        summary.special_mode = Some("diagnostic trace");
        eprintln!("diagnostic trace: these times do not qualify a stock comparison");
    }
    let names: Vec<&str> = match rest {
        [] if verb == "fresh-tests" => vec!["zed", "uv", "ripgrep", "tokio", "semver"],
        [] if verb == "observer" => vec!["ripgrep"],
        [] if verb == "replay" => vec!["ripgrep", "tokio"],
        [] if matches!(verb.as_str(), "edit" | "worktree" | "worktree-edit") => {
            EDITS.iter().map(|&(name, _)| name).collect()
        }
        [] => DEFAULT.to_vec(),
        names => names.iter().map(String::as_str).collect(),
    };
    bench::release(command, || {
        let measured = measure(
            verb,
            (&names, runs, &base, clients),
            tracing,
            directory,
            profile,
            &mut summary,
        );
        summary.print();
        // The records of the measures that ended are true samples, also when a later measure failed.
        let written = summary.write(&command.join(" "));
        measured.and(written)
    })
}

/// Runs the measures of `verb` for each project of `names`, and keeps each measure in `summary`.
fn measure(
    verb: &str,
    (names, runs, base, clients): (&[&str], usize, &Base, usize),
    tracing: bool,
    directory: Option<&Path>,
    profile: Option<&str>,
    summary: &mut Summary,
) -> Result<(), String> {
    // On Linux a run under `taskset` gives each tool the same CPU set, and the line records it.
    if let Ok(status) = fs::read_to_string("/proc/self/status")
        && let Some(cpus) = status.lines().find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
    {
        println!("cpus {}", cpus.trim());
    }
    let mut projects = names.iter().copied();
    match verb {
        "fresh-tests" => {
            let Base::Sr(previous) = base else {
                return Err("lab fresh-tests requires --against PATH to a baseline sr".to_owned());
            };
            let sr = sr(summary)?;
            projects.try_for_each(|name| fresh::project(name, runs, [previous, &sr], summary))
        }
        "observer" => {
            summary.special_mode = Some("observer control");
            let sr = sr(summary)?;
            projects.try_for_each(|name| observer(name, runs, &sr, summary))
        }
        "fetch" => {
            let sr = sr(summary)?;
            projects.try_for_each(|name| fetch(name, runs, &sr, summary))
        }
        "lock" => {
            let sr = sr(summary)?;
            projects.try_for_each(|name| lock(name, runs, &sr, tracing, summary))
        }
        "build" | "check" | "test" | "bench" | "doc" | "coverage" => {
            let sr = sr(summary)?;
            projects.try_for_each(|name| workflow(name, runs, (&sr, base), (verb, profile), summary))
        }
        "edit" => {
            let sr = sr(summary)?;
            projects.try_for_each(|name| edit_loop(name, runs, (&sr, base), summary))
        }
        "replay" => {
            let sr = sr(summary)?;
            projects.try_for_each(|name| replay::run(name, runs, &sr, base, summary))
        }
        "worktree" | "worktree-edit" => {
            worktree(names, (runs, verb == "worktree-edit"), (&sr(summary)?, base), summary)
        }
        "since" => {
            let sr = sr(summary)?;
            projects.try_for_each(|name| since(name, runs, &sr, summary))
        }
        "agents" => agents(names, (runs, clients), (&sr(summary)?, base), summary),
        "staging" => staging(&sr(summary)?),
        "tls" => tls(runs),
        _ => match directory {
            Some(directory) => {
                let archives = archives(directory)?
                    .into_iter()
                    .map(|(checksum, name, version)| {
                        (
                            directory.join(format!("{name}-{version}.crate")),
                            checksum,
                            name,
                            version,
                        )
                    })
                    .collect::<Vec<_>>();
                unpack_archives("fixture", &archives)
            }
            None => projects.try_for_each(unpack),
        },
    }
}

/// Selects the requested executable or builds the release `sr`. The lab records its version and digest.
fn sr(summary: &mut Summary) -> Result<PathBuf, String> {
    let sr = match std::env::var_os("SUBROSA_BENCH_SR") {
        Some(path) => fs::canonicalize(&path).map_err(named(&path))?,
        None => release_sr()?,
    };
    summary.version("sr", &sr)?;
    Ok(sr)
}

/// The release `sr` of this checkout, built first.
pub(crate) fn release_sr() -> Result<PathBuf, String> {
    step(
        "build the release subrosa",
        &mut run::cargo(&["build", "--quiet", "--locked", "--release", "--bin", "sr"]),
    )?;
    Ok(root()
        .join("target/release")
        .join(format!("sr{}", std::env::consts::EXE_SUFFIX)))
}

/// What one run of a tool cost.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Cost {
    /// The wall time, in seconds.
    pub(crate) wall: f64,
    /// The CPU time of the process tree, in seconds, where the tool ran as a process.
    cpu: Option<f64>,
    /// The native source for CPU seconds.
    cpu_counter: &'static str,
    /// The network counters of the host over the run, where the lab reads them.
    host: Option<Counters>,
    /// Bytes written to the device during the run ([`Writes`]).
    device_written: Option<u64>,
    /// The workload peak in the native memory measure of this host.
    pub(crate) memory: process::Memory,
}

/// The network counters of the host.
#[derive(Clone, Copy, Debug)]
struct Counters {
    /// The bytes received, on each interface but loopback and the tunnels of the lab host.
    received: u64,
    /// The TCP connections that the host opened.
    opens: u64,
    /// The TCP segments that the host sent again.
    retransmits: u64,
}

/// The device counter before a timed run: the count of the bytes that reached the device. It counts the whole device,
/// so it holds each flushed write of the tool and of each descendant, and each other write of the host in the run.
struct Writes {
    dir: PathBuf,
    bytes: u64,
}

impl Writes {
    fn start(dir: &Path) -> Option<Self> {
        Some(Self {
            bytes: Self::written(dir)?,
            dir: dir.to_path_buf(),
        })
    }

    fn bytes(self) -> Option<u64> {
        Self::written(&self.dir)?.checked_sub(self.bytes)
    }

    /// The sectors that the block device of `dir` wrote, as bytes. Worktrees and temporary stores must share the
    /// device. A memory filesystem has no block device.
    #[cfg(target_os = "linux")]
    fn written(dir: &Path) -> Option<u64> {
        use std::os::unix::fs::MetadataExt;

        let device = fs::metadata(dir).ok()?.dev();
        if device != fs::metadata(std::env::temp_dir()).ok()?.dev() {
            return None;
        }
        // Linux dev_t packs each major and minor number in two parts.
        let major = (device >> 8 & 0xfff) | (device >> 32 & !0xfff);
        let minor = (device & 0xff) | (device >> 12 & !0xff);
        let block = fs::canonicalize(format!("/sys/dev/block/{major}:{minor}")).ok()?;
        // A partition belongs to the disk one level above it.
        let disk = if block.join("partition").is_file() {
            block.parent()?
        } else {
            &block
        };
        let stat = fs::read_to_string(disk.join("stat")).ok()?;
        stat.split_whitespace().nth(6)?.parse::<u64>().ok()?.checked_mul(512)
    }

    /// The sum of `Bytes (Write)` in the statistics of each block storage driver of the Mac, which `ioreg` prints: one
    /// driver for each physical device. An APFS volume has no counter of its own.
    #[cfg(target_os = "macos")]
    fn written(_: &Path) -> Option<u64> {
        let drivers = ["-c", "IOBlockStorageDriver", "-r", "-w", "0", "-d", "1"];
        let output = Command::new("/usr/sbin/ioreg").args(drivers).output().ok()?;
        let text = String::from_utf8_lossy(&output.stdout);
        let mut counts = (text.split("\"Bytes (Write)\"=").skip(1))
            .map(|rest| {
                rest.split(|digit: char| !digit.is_ascii_digit())
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
            .peekable();
        counts.peek()?;
        counts.sum()
    }

    /// The raw value of the counter `Disk Write Bytes/sec` of the physical disks of Windows: the count of the bytes
    /// that each disk wrote.
    #[cfg(windows)]
    fn written(_: &Path) -> Option<u64> {
        let query =
            "(Get-CimInstance Win32_PerfRawData_PerfDisk_PhysicalDisk -Filter \"Name='_Total'\").DiskWriteBytesPersec";
        let output = Command::new("powershell.exe")
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", query])
            .output()
            .ok()?;
        String::from_utf8_lossy(&output.stdout).trim().parse().ok()
    }
}

impl Counters {
    /// The counts from `self` to `later`.
    fn until(self, later: Self) -> Self {
        Self {
            received: later.received.saturating_sub(self.received),
            opens: later.opens.saturating_sub(self.opens),
            retransmits: later.retransmits.saturating_sub(self.retransmits),
        }
    }
}

/// The network counters of this host: `/proc/net` on Linux, and physical adapters with `netstat` on Windows.
/// macOS shares its counters with other work, so it gives `None`.
fn counters() -> Option<Counters> {
    if cfg!(target_os = "linux") {
        // Each line after the two lines of the header: `<interface>: <received bytes> ...`. An ifb device and a
        // tunnel carry bytes that a real interface counts too.
        let dev = fs::read_to_string("/proc/net/dev").ok()?;
        let received = (dev.lines().skip(2))
            .filter_map(|line| line.split_once(':'))
            .filter(|(name, _)| {
                !["lo", "ifb", "tailscale"]
                    .iter()
                    .any(|skip| name.trim().starts_with(skip))
            })
            .filter_map(|(_, fields)| fields.split_whitespace().next()?.parse::<u64>().ok())
            .sum();
        // Two lines start with `Tcp:`: the names, then the values.
        let snmp = fs::read_to_string("/proc/net/snmp").ok()?;
        let mut tcp = snmp.lines().filter_map(|line| line.strip_prefix("Tcp:"));
        let (names, values) = (tcp.next()?, tcp.next()?);
        let field = |wanted: &str| {
            (names.split_whitespace().zip(values.split_whitespace()))
                .find(|(name, _)| *name == wanted)
                .and_then(|(_, value)| value.parse().ok())
        };
        Some(Counters {
            received,
            opens: field("ActiveOpens")?,
            retransmits: field("RetransSegs")?,
        })
    } else if cfg!(windows) {
        // `netstat -e` overcounts bytes on the lab host. Read each physical adapter once.
        let interfaces = Command::new("pwsh")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "(Get-NetAdapter -Physical | Get-NetAdapterStatistics | Measure-Object ReceivedBytes -Sum).Sum",
            ])
            .output()
            .ok()?;
        if !interfaces.status.success() {
            return None;
        }
        let received = String::from_utf8(interfaces.stdout).ok()?.trim().parse().ok()?;
        // A line of each TCP section of `-s`: `Active Opens   = <count>`.
        let statistics = String::from_utf8(Command::new("netstat").arg("-s").output().ok()?.stdout).ok()?;
        let sum = |wanted: &str| -> u64 {
            (statistics.lines())
                .filter_map(|line| {
                    line.trim()
                        .strip_prefix(wanted)?
                        .trim()
                        .strip_prefix('=')?
                        .trim()
                        .parse::<u64>()
                        .ok()
                })
                .sum()
        };
        Some(Counters {
            received,
            opens: sum("Active Opens"),
            retransmits: sum("Segments Retransmitted"),
        })
    } else {
        None
    }
}

/// Runs `command` as a child of `sys::process`, which gives the CPU time of its tree on each host, and measures it. A
/// run that passes `deadline` ends its tree. A failure includes the command and its standard error.
pub(crate) fn timed(command: &Command, deadline: Duration) -> Result<Cost, String> {
    ran(command, deadline, false).map(|(cost, ..)| cost)
}

/// Runs `command` as [`timed`] does, and gives its standard error. With `stdout`, it also gives its standard output.
fn ran(command: &Command, deadline: Duration, stdout: bool) -> Result<(Cost, String, String), String> {
    let spec = ProcessSpec {
        deadline: Some(deadline),
        stdout,
        ..spec(command)
    };
    let (cost, status, out, stderr) = completed(&spec)?;
    if status != Status::Exited(0) {
        return Err(command_error(&spec, status, &stderr));
    }
    Ok((cost, out, stderr))
}

/// Keeps each compiler and linker diagnostic for a failed measurement.
fn command_error(spec: &ProcessSpec, status: Status, stderr: &str) -> String {
    format!(
        "{} {:?} in {}: {}\n{stderr}",
        spec.program.display(),
        spec.args,
        spec.dir.display(),
        status.ended(spec.deadline)
    )
}

/// Captures both streams and the cost even when the measured command fails.
pub(crate) fn completed(spec: &ProcessSpec) -> Result<(Cost, Status, String, String), String> {
    let (cost, results) = measured(std::slice::from_ref(spec), true)?;
    let ran = results.into_iter().next().expect("one command has one result");
    let (mut out, mut errors) = (String::new(), Vec::new());
    if spec.stdout {
        ran.stdout
            .reader()
            .and_then(|mut reader| reader.read_to_string(&mut out))
            .map_err(named(&spec.program))?;
    }
    ran.stderr
        .reader()
        .and_then(|mut reader| reader.read_to_end(&mut errors))
        .map_err(named(&spec.program))?;
    let stderr = String::from_utf8_lossy_owned(errors);
    if let Some(at) = spec.args.iter().position(|arg| arg == "--trace")
        && let Some(path) = spec.args.get(at + 1)
    {
        write(Path::new(path).with_extension("stderr"), stderr.as_bytes())?;
    }
    Ok((cost, ran.status, out, stderr))
}

/// Records one prepared corpus command with the same measurement boundary as the paired lab workflows.
fn capture(file: &Path, dir: &Path, program: &str, args: &[String]) -> Result<(), String> {
    let program = process::found(program).ok_or_else(|| format!("lab capture cannot find {program}"))?;
    let mut command = Command::new(&program);
    command.args(args).current_dir(dir);
    let spec = ProcessSpec {
        stdout: true,
        deadline: Some(BUILD),
        ..spec(&command)
    };
    let (cost, results) = measured(std::slice::from_ref(&spec), true)?;
    let ran = results.into_iter().next().expect("one command has one result");
    std::io::copy(
        &mut ran.stdout.reader().map_err(named(&program))?,
        &mut std::io::stdout(),
    )
    .map_err(named(&program))?;
    std::io::copy(
        &mut ran.stderr.reader().map_err(named(&program))?,
        &mut std::io::stderr(),
    )
    .map_err(named(&program))?;
    if ran.status != Status::Exited(0) {
        return Err(format!("{}: {}", program.display(), ran.status.ended(spec.deadline)));
    }
    let mut record = Writer::new();
    record.object_start();
    record.key("resource_scope");
    record.string("workload");
    record.key("directory");
    record.string(&dir.to_string_lossy());
    record.key("argv");
    record.array_start();
    record.string(&program.to_string_lossy());
    for arg in args {
        record.string(arg);
    }
    record.array_end();
    cost.write_fields(&mut record);
    record.object_end();
    write(file, record.finish())
}

/// Host counters bracket the whole trial. Output decoding and reporting run after its last client exits.
fn measured(specs: &[ProcessSpec], collect: bool) -> Result<(Cost, Vec<process::ProcessResult>), String> {
    let first = specs.first().ok_or("a workload needs a client")?;
    let before = collect.then(counters).flatten();
    let writes = collect.then(|| Writes::start(&first.dir)).flatten();
    let trial = process::measure(specs, collect).map_err(named(&first.program))?;
    Ok((
        Cost {
            wall: trial.wall.as_secs_f64(),
            cpu: trial.cpu.map(|cpu| cpu.as_secs_f64()),
            cpu_counter: trial.cpu_counter,
            memory: trial.memory,
            host: before.and_then(|before| counters().map(|after| before.until(after))),
            device_written: writes.and_then(Writes::bytes),
        },
        trial.results,
    ))
}

/// `command`, whose program is absolute, as a child of `sys::process`: the environment of this process with the
/// changes of the command.
pub(crate) fn spec(command: &Command) -> ProcessSpec {
    let mut env: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => env.insert(name.to_owned(), value.to_owned()),
            None => env.remove(name),
        };
    }
    let program = PathBuf::from(command.get_program());
    let args = command.get_args().map(OsStr::to_owned).collect();
    let dir = (command.get_current_dir()).map_or_else(|| root().to_owned(), Path::to_path_buf);
    ProcessSpec {
        stdout: false,
        ..ProcessSpec::new(program, args, env.into_iter().collect(), dir)
    }
}

/// The `cargo` binary of `toolchain`, not the proxy of rustup, so no proxy start counts against Cargo. rustup installs a
/// toolchain that it lacks first, outside each measure.
pub(crate) fn cargo_binary(toolchain: &str) -> Result<PathBuf, String> {
    run::installed_cargo(toolchain).or_else(|_| {
        bench::install("lab", toolchain)?;
        run::installed_cargo(toolchain)
    })
}

/// A command of the Cargo of `toolchain` in `dir`, with the empty Cargo home `home`.
pub(crate) fn cargo_command(cargo: &Path, toolchain: &str, dir: &Path, home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(cargo);
    command.args(args).current_dir(dir);
    bench::plain_cargo(&mut command, toolchain).env("CARGO_HOME", home);
    command
}

/// A command of Mr. Boxington at `mbx` in `tree` with the Cargo arguments `args`: the Cargo at `cargo`, with its home
/// and the cache of Mr. Boxington in `trial`, and no remote cache.
fn mbx_command(mbx: &Path, (cargo, toolchain): (&Path, &str), (tree, trial): (&Path, &Path), args: &[&str]) -> Command {
    let mut command = cargo_command(mbx, toolchain, tree, &trial.join("home"), args);
    // The platform default can put compiled objects outside the trial.
    command
        .env("CARGO", cargo)
        .env("MBX_CACHE_DIR", trial.join("cache/mbx"))
        .env("MBX_REMOTE_URL", "")
        .env("MBX_DISPLAY", "plain");
    command
}

/// A command of `sr` in `dir` with the store, its private Cargo home, and the arguments of [`sr_toolchain`].
pub(crate) fn sr_command(sr: &Path, dir: &Path, (store, toolchain): (&Path, &[String]), args: &[&str]) -> Command {
    let mut command = Command::new(sr);
    command
        .env("CARGO_HOME", store.with_added_extension("cargo-home"))
        .arg("--set")
        .arg(format!("store={}", store.display()))
        .args(toolchain)
        .args(args)
        .current_dir(dir);
    command
}

/// Arguments selecting `cargo`'s compiler, where [`cargo_binary`] supplies `cargo` for `toolchain`. Sets
/// `toolchains.<toolchain>` and `toolchains.stable` to its sysroot containing `bin/cargo`. Projects without channels
/// select stable. So both tools compile with one compiler, and no measured run of subrosa installs a toolchain.
pub(crate) fn sr_toolchain(cargo: &Path, toolchain: &str) -> Vec<String> {
    let sysroot = cargo.parent().and_then(Path::parent).unwrap_or(cargo);
    ([toolchain, "stable"].into_iter())
        .flat_map(|name| ["--set".to_owned(), format!("toolchains.{name}={}", sysroot.display())])
        .collect()
}

/// The requests and the connections of a run of `command`, from the debug log of curl.
fn curl_counts(mut command: Command) -> Result<(usize, usize), String> {
    command
        .env("CARGO_HTTP_DEBUG", "true")
        .env("CARGO_LOG", "network=debug");
    let output = command.output().map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!("{command:?}: {}", String::from_utf8_lossy(&output.stderr)));
    }
    let log = String::from_utf8_lossy(&output.stderr);
    let requests = log.lines().filter(|line| line.contains("http-debug: > GET ")).count();
    // An older curl writes `Connected to`, and curl 8.21 writes `Established connection to`.
    let connections = (log.lines())
        .filter(|line| {
            line.contains("http-debug: * Connected to ") || line.contains("http-debug: * Established connection to ")
        })
        .count();
    Ok((requests, connections))
}

/// A new empty directory for the work of a measure.
pub(crate) fn scratch(name: &str) -> Result<crate::scratch::Scratch, String> {
    let mut dir = crate::scratch::Scratch::new(name).map_err(|error| error.to_string())?;
    dir.keep = true;
    Ok(dir)
}

/// The tool that each measure compares with the `sr` of this checkout: Cargo, or the tool of `--against`.
enum Base {
    Cargo,
    /// Another `sr`. Two copies of one binary give an A/A run. The range of its ratios is the noise floor of a measure
    /// (`benches/README.md`).
    Sr(PathBuf),
    Mbx(PathBuf),
    Blaze(PathBuf),
    /// huacnlee/cargo, at equal work, or with its own defaults (`own`).
    Fork {
        cargo: PathBuf,
        own: bool,
    },
    /// Mitts, at equal work, or with its own defaults (`own`).
    Mitts {
        mitts: PathBuf,
        own: bool,
    },
    /// Forge or Flint (`name`): Cargo with a code generator of its own and a store that each checkout shares, or with
    /// LLVM (`llvm`), which separates the reuse of the store from the code generator. `label` names it in each line.
    Own {
        name: &'static str,
        label: &'static str,
        path: PathBuf,
        llvm: bool,
    },
}

impl Base {
    /// The tool at `path`, which the first word of its `--version` names. `summary` records that line.
    fn of(path: &Path, summary: &mut Summary) -> Result<Self, String> {
        let path = match fs::canonicalize(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && path.components().count() == 1 => {
                process::found(path).ok_or(error)
            }
            result => result,
        }
        .map_err(named(&path))?;
        // Forge and Flint pass `--version` to Cargo, so the name of the executable names each of them.
        if let Some(name) = ["forge", "flint"]
            .into_iter()
            .find(|name| path.file_stem() == Some(OsStr::new(name)))
        {
            let text = run::output(Command::new(&path).arg(format!("--{name}-version")))?;
            let line = text.lines().next().unwrap_or_default().to_owned();
            println!("against: {line}");
            summary.versions.insert("against", line);
            return Ok(Self::Own {
                name,
                label: name,
                path,
                llvm: false,
            });
        }
        let line = summary.version("against", &path)?;
        Ok(match line.split_whitespace().next().unwrap_or_default() {
            "subrosa" => Self::Sr(path),
            "mbx" | "mr-boxington" => Self::Mbx(path),
            "blaze" => Self::Blaze(path),
            "cargo" if line.contains("huacnlee/cargo") => Self::Fork {
                cargo: path,
                own: false,
            },
            "mitts" => Self::Mitts {
                mitts: path,
                own: false,
            },
            _ => return Err(format!("{}: the lab measures no such tool: {line}", path.display())),
        })
    }

    /// The name of the base tool in each line.
    const fn name(&self) -> &'static str {
        match self {
            Self::Cargo => "cargo",
            Self::Sr(_) => "base",
            Self::Mbx(_) => "mbx",
            Self::Blaze(_) => "blaze",
            Self::Fork { .. } => "cargo-fork",
            Self::Mitts { .. } => "mitts",
            Self::Own { label, .. } => label,
        }
    }

    /// How a measure checks out the trees of this tool and of `sr`. Both take clones against Blaze, which runs no Git
    /// command in a worktree.
    const fn checkout(&self) -> bench::Checkout {
        match self {
            Self::Blaze(_) => bench::Checkout::Clone,
            _ => bench::Checkout::Worktree,
        }
    }

    /// The floor of a gate against this tool: `cargo` against Cargo (overview §16.2), and 1 (no slower) against each
    /// other tool.
    const fn floor(&self, cargo: u32) -> u32 {
        match self {
            Self::Cargo => cargo,
            _ => 1,
        }
    }

    /// Give Blaze a fresh build store. Only its installed toolchain records enter the trial before timing.
    fn prepare(&self, trial: &Path, tree: &Path) -> Result<(), String> {
        let Self::Blaze(blaze) = self else { return Ok(()) };
        // The disposable worktree can hold filesystem event records from the previous trial.
        run::output(run::git(tree).args(["clean", "-fdx", "--", ".blaze/v2"]))?;
        let shelf = Path::new(".blaze/v2/toolchain");
        let bundle = blaze.with_file_name("toolchain");
        let installed = std::env::home_dir().map(|home| home.join(shelf));
        let source = if bundle.is_dir() {
            Some(bundle)
        } else {
            installed.clone()
        }
        .ok_or("cannot locate the installed Blaze toolchain")?;
        let dest = trial.join("home").join(shelf);
        let copy = || -> std::io::Result<()> {
            let mut folders = vec![(source.clone(), dest.clone())];
            if !source.join("clang").is_dir()
                && let Some(clang) = installed.map(|root| root.join("clang")).filter(|dir| dir.is_dir())
            {
                folders.push((clang, dest.join("clang")));
            }
            // Visit each installed directory once. The C toolchain includes relative links to its drivers.
            while let Some((from, to)) = folders.pop() {
                fs::create_dir_all(&to)?;
                for entry in fs::read_dir(from)? {
                    let entry = entry?;
                    let (path, copy) = (entry.path(), to.join(entry.file_name()));
                    let kind = entry.file_type()?;
                    if kind.is_dir() {
                        folders.push((path, copy));
                        continue;
                    }
                    #[cfg(unix)]
                    if kind.is_symlink() {
                        std::os::unix::fs::symlink(fs::read_link(path)?, copy)?;
                        continue;
                    }
                    fs::copy(path, copy)?;
                }
            }
            Ok(())
        };
        copy().map_err(|error| format!("copy Blaze toolchain from {}: {error}", source.display()))
    }

    /// Checks that a tool kept its build state in the trial. A later trial must start with an empty cache.
    fn held(&self, trial: &Path) -> Result<(), String> {
        match self {
            Self::Mbx(_) if !trial.join("cache/mbx").is_dir() => {
                Err("Mr. Boxington kept no cache in the trial directory".to_owned())
            }
            Self::Mitts { .. } if !trial.join("cache/mitts").is_dir() => {
                Err("Mitts kept no cache in the trial directory".to_owned())
            }
            Self::Own { name, .. } if !trial.join("own").is_dir() => {
                Err(format!("{name} kept no home in the trial directory"))
            }
            Self::Fork { .. } if !trial.join("home/targets").is_dir() => Err(
                "huacnlee/cargo kept no build directory in the CARGO_HOME of its trial, so no trial of it starts empty"
                    .to_owned(),
            ),
            _ => Ok(()),
        }
    }

    /// Releases the private checkout and home after the last measured Blaze command on macOS.
    fn release(&self, tree: &Path, trial: &Path) -> Result<(), String> {
        if cfg!(target_os = "macos") && matches!(self, Self::Blaze(_)) {
            // Moving the checkout ends its journal helper. Detached garbage collection runs with the home as its cwd.
            let moved = tree.with_extension("retired");
            fs::rename(tree, &moved).map_err(named(tree))?;
            let mut files = Command::new("/usr/sbin/lsof");
            files
                .args(["-nP", "-t", "-a", "-c", "blaze", "-d", "cwd", "+r1"])
                .arg(&moved)
                .arg(trial.join("home"));
            let (_, status, _, error) = completed(&ProcessSpec {
                deadline: Some(BUILD),
                ..spec(&files)
            })?;
            // lsof exits with 1 and no diagnostic when the first scan finds no matching process.
            if !matches!(status, Status::Exited(0 | 1)) || !error.is_empty() {
                return Err(format!(
                    "wait for Blaze to release {}: {}\n{error}",
                    moved.display(),
                    status.ended(Some(BUILD))
                ));
            }
            fs::rename(&moved, tree).map_err(named(tree))?;
        }
        Ok(())
    }

    /// The command of the base tool that runs the Cargo arguments `args` in `tree` with the state of `trial`, and the
    /// directory of its outputs, which a clean rebuild removes: none for Blaze, which writes no `target/`. `cargo` is
    /// the Cargo binary, its toolchain, and the compiler arguments of `sr` ([`sr_toolchain`]). Another `sr` takes
    /// `native`. Blaze takes only the verb.
    fn command(
        &self,
        (cargo, toolchain, compiler): (&Path, &str, &[String]),
        (tree, trial): (&Path, &Path),
        (args, native): (&[&str], &[&str]),
    ) -> (Command, Option<PathBuf>) {
        match self {
            Self::Cargo => {
                let mut command = cargo_command(cargo, toolchain, tree, &trial.join("home"), args);
                command.env("CARGO_TARGET_DIR", trial.join("target"));
                (command, Some(trial.join("target")))
            }
            Self::Sr(other) => (
                sr_command(other, tree, (&trial.join("base-store"), compiler), native),
                Some(tree.join("target")),
            ),
            Self::Mbx(mbx) => (
                mbx_command(mbx, (cargo, toolchain), (tree, trial), args),
                Some(tree.join("target")),
            ),
            Self::Blaze(blaze) => {
                let mut command = Command::new(blaze);
                command.arg(args[0]).env("HOME", trial.join("home")).current_dir(tree);
                (command, None)
            }
            Self::Fork { cargo: fork, own } => {
                let mut command = cargo_command(fork, toolchain, tree, &trial.join("home"), args);
                command.env("CARGO_FORK_AUTO_UPDATE", "0");
                if !own {
                    // Equal work: LLVM and one front-end thread, as stock rustc, and the debug information of Cargo.
                    command
                        .env("CARGO_DEV_CRANELIFT", "0")
                        .env("CARGO_RUSTC_THREADS", "1")
                        .args(["--config", "profile.dev.debug=true"]);
                }
                (command, Some(tree.join("target")))
            }
            Self::Mitts { mitts, own } => {
                let mut command = cargo_command(mitts, toolchain, tree, &trial.join("home"), args);
                command.env("MITTS_CACHE_DIR", trial.join("cache/mitts"));
                if !own {
                    // Equal work: the units of the workspace serve each worktree, as in subrosa.
                    command.env("MITTS_SHARE_WORKSPACE_CRATES", "1");
                }
                (command, Some(tree.join("target")))
            }
            Self::Own { name, path, llvm, .. } => {
                let mut command = Command::new(path);
                command.arg(args[0]);
                if *llvm {
                    command.arg("--llvm");
                }
                command.args(&args[1..]).current_dir(tree);
                // The archive holds `bin/<name>` and `backend/`, whose plugin matches the toolchain of its manifest.
                let root = path.parent().and_then(Path::parent).unwrap_or(path);
                let backend = format!("backend/librustc_codegen_{name}{}", std::env::consts::DLL_SUFFIX);
                let upper = name.to_uppercase();
                // The tool sets the flags and the wrapper of rustc that load its plugin, so the lab sets neither.
                bench::plain_cargo(&mut command, toolchain)
                    .env_remove("RUSTC_WRAPPER")
                    .env_remove("RUSTC_WORKSPACE_WRAPPER")
                    .env("CARGO_HOME", trial.join("home"))
                    .env(format!("{upper}_HOME"), trial.join("own"))
                    .env(format!("{upper}_BACKEND"), root.join(backend))
                    // Equal work: each core, as Cargo uses them. The default leaves four cores to the user.
                    .env(format!("{upper}_POWER"), "max");
                (command, Some(tree.join("target")))
            }
        }
    }
}

/// The costs of the runs of a base tool and of subrosa in one measure.
struct Turns {
    /// The name of the base tool in each line.
    name: &'static str,
    base: Vec<Cost>,
    sr: Vec<Cost>,
}

impl Turns {
    const fn of(name: &'static str) -> Self {
        Self {
            name,
            base: Vec::new(),
            sr: Vec::new(),
        }
    }

    /// Runs turn `index`: each tool once, the base tool first in an even turn.
    fn turn(
        &mut self,
        index: usize,
        base: impl FnOnce() -> Result<Cost, String>,
        sr: impl FnOnce() -> Result<Cost, String>,
    ) -> Result<(), String> {
        if index.is_multiple_of(2) {
            self.base.push(base()?);
            self.sr.push(sr()?);
        } else {
            self.sr.push(sr()?);
            self.base.push(base()?);
        }
        Ok(())
    }

    /// Keeps one turn whose two runs the caller ran.
    fn push(&mut self, base: Cost, sr: Cost) {
        self.base.push(base);
        self.sr.push(sr);
    }

    /// Prints each sample and a line for each tool of the measure `what`. Then it prints the median and the range of the
    /// ratio of the cost of the base tool to the cost of subrosa in each turn, which it returns. A ratio above 1 means
    /// that subrosa took less. Each floor of overview §16.2 is such a ratio.
    fn report(&self, what: &str) -> Ratio {
        for (tool, costs) in [(self.name, &self.base), ("sr", &self.sr)] {
            for (turn, cost) in costs.iter().enumerate() {
                println!("sample {what} {tool} {turn} {cost:?}");
            }
            println!("{what}: {tool} {}", summary(costs));
        }
        let pairs = || self.base.iter().zip(&self.sr);
        let wall: Vec<f64> = pairs().map(|(base, sr)| base.wall / sr.wall).collect();
        let source = |costs: &[Cost]| same_counter(costs.iter().map(|cost| cost.cpu_counter));
        let comparable = source(&self.base)
            .zip(source(&self.sr))
            .is_some_and(|(base, sr)| self.name == "collector off" || base == sr);
        let cpu: Vec<f64> = pairs()
            .filter(|_| comparable)
            .filter_map(|(base, sr)| {
                let (base, sr) = (base.cpu?, sr.cpu?);
                (base > 0.0 && sr > 0.0).then_some(base / sr)
            })
            .collect();
        let mut line = format!(
            "{what}: {} / sr in each turn, wall {}",
            self.name,
            spread(wall.clone(), "")
        );
        if cpu.len() == self.base.len() && !cpu.is_empty() {
            write!(line, ", cpu {}", spread(cpu.clone(), "")).unwrap_or_default();
        }
        println!("{line}");
        Ratio {
            wall: median(wall),
            cpu: (cpu.len() == self.base.len() && !cpu.is_empty()).then(|| median(cpu)),
        }
    }
}

/// The medians of the ratios of one measure ([`Turns::report`]).
struct Ratio {
    wall: f64,
    cpu: Option<f64>,
}

/// Each measure of a run, for the last lines of the run and for its records.
#[derive(Default)]
struct Summary {
    /// One early measurement uses the default build settings and the workflow's primary comparison tool.
    quick: bool,
    /// The base tool runs with its own defaults (`--own-defaults`), so each measure is a published number.
    own: bool,
    /// Controls and diagnostic runs have their own mode in the raw records.
    special_mode: Option<&'static str>,
    /// The first line of the `--version` of each tool, by its role.
    versions: BTreeMap<&'static str, String>,
    /// Binary identities distinguish an A/A control from an older release with the same version.
    binaries: BTreeMap<&'static str, B3>,
    measures: Vec<Measure>,
    disks: Vec<Disk>,
}

/// One measure: its name, its base tool, the floor of its gate (none: a published number), its turns, and their medians.
struct Measure {
    what: String,
    base: &'static str,
    floor: Option<u32>,
    turns: Vec<(Cost, Cost)>,
    ratio: Ratio,
}

/// The bytes of the state of a base tool and of subrosa after a workload: the logical and the allocated bytes of each.
struct Disk {
    what: String,
    base: &'static str,
    floor: Option<u32>,
    bytes: [u64; 4],
}

impl Summary {
    /// The first line of `program --version`, which the records keep as the version of `role`. Cargo starts a plugin
    /// `cargo-<name>` with `<name>` as its first argument, so a plugin takes it here too.
    fn version(&mut self, role: &'static str, program: &Path) -> Result<String, String> {
        let mut command = Command::new(program);
        if let Some(name) = (program.file_stem().and_then(OsStr::to_str)).and_then(|stem| stem.strip_prefix("cargo-")) {
            command.arg(name);
        }
        let text = run::output(command.arg("--version"))?;
        let line = text.lines().next().unwrap_or_default().to_owned();
        println!("{role}: {line}");
        if matches!(role, "sr" | "mbx" | "against") {
            let mut file = fs::File::open(program).map_err(named(program))?;
            self.binaries.insert(role, B3::read(&mut file).map_err(named(program))?);
        }
        self.versions.insert(role, line.clone());
        Ok(line)
    }

    /// Prints and keeps the measure `what` of `turns`: a gate with `floor`, or a published number with `--own-defaults`.
    fn gate(&mut self, turns: &Turns, what: String, floor: u32) {
        self.keep(turns, what, (!self.own && self.special_mode.is_none()).then_some(floor));
    }

    /// Prints and keeps the measure `what` of `turns`, a published number and no gate.
    fn publish(&mut self, turns: &Turns, what: String) {
        self.keep(turns, what, None);
    }

    fn keep(&mut self, turns: &Turns, what: String, floor: Option<u32>) {
        let ratio = turns.report(&what);
        let pairs = turns.base.iter().copied().zip(turns.sr.iter().copied()).collect();
        self.measures.push(Measure {
            what,
            base: turns.name,
            floor,
            turns: pairs,
            ratio,
        });
    }

    /// Prints and keeps the logical and the allocated bytes of the state of the base tool `base` and of subrosa after
    /// the workload `what` ([`subrosa::store::footprint`]): a gate of the ratio of their allocated bytes with `floor`, or a published number.
    fn disk(&mut self, what: String, (base, floor): (&'static str, Option<u32>), [theirs, ours]: [(u64, u64); 2]) {
        println!(
            "{what}: {base} / sr, logical {:.3}, allocated {:.3}",
            theirs.0 as f64 / ours.0 as f64,
            theirs.1 as f64 / ours.1 as f64
        );
        self.disks.push(Disk {
            what,
            base,
            floor: floor.filter(|_| !self.own),
            bytes: [theirs.0, theirs.1, ours.0, ours.1],
        });
    }

    /// Prints the geometric mean of the median ratios of the gates, then each gate below its floor. The mean never
    /// replaces the gate of a measure, because it can hide a measure that loses.
    fn print(&self) {
        let gates: Vec<(&Measure, u32)> = (self.measures.iter())
            .filter_map(|measure| Some((measure, measure.floor?)))
            .collect();
        if !gates.is_empty() {
            let mean =
                |values: Vec<f64>| (values.iter().map(|value| value.ln()).sum::<f64>() / values.len() as f64).exp();
            let wall = mean(gates.iter().map(|(measure, _)| measure.ratio.wall).collect());
            let mut line = format!(
                "summary: geometric mean of the median ratios, wall {wall:.3} of {} gates",
                gates.len()
            );
            let cpu: Vec<f64> = gates.iter().filter_map(|(measure, _)| measure.ratio.cpu).collect();
            if !cpu.is_empty() {
                let count = cpu.len();
                write!(line, ", cpu {:.3} of {count}", mean(cpu)).unwrap_or_default();
            }
            println!("{line}");
        }
        for (measure, floor) in gates
            .iter()
            .filter(|(measure, floor)| measure.ratio.wall < f64::from(*floor))
        {
            println!(
                "summary: sr misses {} against {}: wall {:.3}, floor {floor}",
                measure.what, measure.base, measure.ratio.wall
            );
        }
        for disk in &self.disks {
            let [_, theirs, _, ours] = disk.bytes;
            if let Some(floor) = disk.floor
                && (theirs as f64 / ours as f64) < f64::from(floor)
            {
                println!("summary: sr misses {} against {}: floor {floor}", disk.what, disk.base);
            }
        }
    }

    /// Appends a record of each measure to `benchmarks/raw/<host>/lab.jsonl`, which `cargo xtask bench report` reads.
    /// Each time is in nanoseconds and each size in bytes, as exact integers.
    fn write(&self, command: &str) -> Result<(), String> {
        if self.measures.is_empty() && self.disks.is_empty() {
            return Ok(());
        }
        let revision = revision()?;
        let head = |w: &mut Writer, kind: &str, (what, base, floor): (&str, &str, Option<u32>)| {
            w.object_start();
            for (key, value) in [
                ("type", kind),
                ("command", command),
                ("revision", revision.as_str()),
                (
                    "mode",
                    self.special_mode
                        .unwrap_or(if self.own { "own defaults" } else { "equal work" }),
                ),
                ("resource_scope", "workload"),
                ("measure", what),
                ("base", base),
            ] {
                w.key(key);
                w.string(value);
            }
            w.key("floor");
            match floor {
                Some(floor) => w.u64(u64::from(floor)),
                None => w.null(),
            }
            w.key("binaries_blake3");
            w.object_start();
            for (role, digest) in &self.binaries {
                w.key(role);
                w.string(digest.hex().digits(64));
            }
            w.object_end();
            w.key("versions");
            w.object_start();
            for (role, line) in &self.versions {
                w.key(role);
                w.string(line);
            }
            w.object_end();
        };
        let mut out = String::new();
        for measure in &self.measures {
            let mut w = Writer::new();
            head(&mut w, "measure", (&measure.what, measure.base, measure.floor));
            w.key("turns");
            w.array_start();
            for (base, sr) in &measure.turns {
                w.object_start();
                for (key, cost) in [("base", base), ("sr", sr)] {
                    w.key(key);
                    w.object_start();
                    cost.write_fields(&mut w);
                    w.object_end();
                }
                w.object_end();
            }
            w.array_end();
            w.object_end();
            out.push_str(&w.finish());
            out.push('\n');
        }
        for disk in &self.disks {
            let mut w = Writer::new();
            head(&mut w, "disk", (&disk.what, disk.base, disk.floor));
            for (key, bytes) in ["base_logical", "base_allocated", "sr_logical", "sr_allocated"]
                .into_iter()
                .zip(disk.bytes)
            {
                w.key(key);
                w.u64(bytes);
            }
            w.object_end();
            out.push_str(&w.finish());
            out.push('\n');
        }
        let path = bench::baseline_dir()?.join("lab.jsonl");
        let mut file = (fs::OpenOptions::new().create(true).append(true))
            .open(&path)
            .map_err(named(&path))?;
        file.write_all(out.as_bytes()).map_err(named(&path))?;
        println!("records: {}", path.display());
        Ok(())
    }
}

/// The revision of this checkout, with `-dirty` after it when the checkout has changes. A synchronized dev-machine
/// checkout has source identity and no Git metadata.
fn revision() -> Result<String, String> {
    Ok(
        match (std::env::var("DM_SOURCE_REVISION"), std::env::var("DM_SOURCE_STATE")) {
            (Ok(revision), Ok(state)) if !revision.is_empty() && matches!(state.as_str(), "clean" | "dirty") => {
                if state == "dirty" {
                    format!("{revision}-dirty")
                } else {
                    revision
                }
            }
            _ => run::output(run::git(root()).args(["describe", "--always", "--dirty", "--match", "", "--abbrev=40"]))?
                .trim()
                .to_owned(),
        },
    )
}

/// `seconds` as whole nanoseconds. A cost is a finite time, never negative, so the conversion holds.
fn nanoseconds(seconds: f64) -> u64 {
    Duration::try_from_secs_f64(seconds).map_or(u64::MAX, |time| u64::try_from(time.as_nanos()).unwrap_or(u64::MAX))
}

/// The median and the range of the times of `costs`, and the median of each counter.
fn summary(costs: &[Cost]) -> String {
    let mut line = format!("wall {}", spread(costs.iter().map(|cost| cost.wall).collect(), " s"));
    if let Some(cpu) = costs.iter().map(|cost| cost.cpu).collect::<Option<Vec<_>>>()
        && !cpu.is_empty()
    {
        write!(line, ", cpu {}", spread(cpu, " s")).unwrap_or_default();
    }
    if let Some(written) = costs
        .iter()
        .map(|cost| cost.device_written.map(|bytes| bytes as f64))
        .collect::<Option<Vec<_>>>()
    {
        write!(line, ", device writes {}", spread(written, " bytes")).unwrap_or_default();
    }
    let host: Vec<Counters> = costs.iter().filter_map(|cost| cost.host).collect();
    if !host.is_empty() {
        let median = |field: fn(&Counters) -> u64| median(host.iter().map(|counters| field(counters) as f64).collect());
        write!(
            line,
            ", received {:.1} MB, {} connections, {} retransmits",
            median(|counters| counters.received) / 1e6,
            median(|counters| counters.opens),
            median(|counters| counters.retransmits)
        )
        .unwrap_or_default();
    }
    line
}

/// One counter must supply every turn of a tool before the lab reports an aggregate.
pub(crate) fn same_counter<'a>(mut counters: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let first = counters.next()?;
    (!first.is_empty() && counters.all(|counter| counter == first)).then_some(first)
}

/// `<median><unit> (<least> to <most>)`.
pub(crate) fn spread(mut values: Vec<f64>, unit: &str) -> String {
    values.sort_by(f64::total_cmp);
    let (least, most) = (values[0], values[values.len() - 1]);
    format!("{:.3}{unit} ({least:.3} to {most:.3})", median(values))
}

/// The median of `values`: the middle value, or the mean of the two middle values.
pub(crate) fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    match values.len() % 2 {
        0 => (values[middle - 1] + values[middle]) / 2.0,
        _ => values[middle],
    }
}

/// Each upstream Cargo workspace that owns a manifest in the import report. One metadata query covers all its members.
fn fetch_manifests(tree: &Path, cargo: &Path, toolchain: &str, import: &str) -> Result<Vec<PathBuf>, String> {
    let records = import.lines().map(Json::parse).collect::<Result<Vec<_>, _>>()?;
    let report = records
        .iter()
        .find(|row| row.get("type").text() == "report")
        .ok_or("missing import report")?;
    // Windows can give Cargo and the filesystem different prefixes for the same absolute path.
    let canonical = |path: &Path| path.canonicalize().map_err(named(&path));
    let tree = canonical(tree)?;
    let mut pending: BTreeSet<_> = report
        .get("cargo")
        .items()
        .iter()
        .map(|file| tree.join(file.text()))
        .filter(|file| file.file_name() == Some(OsStr::new("Cargo.toml")))
        .collect();
    let mut workspaces = BTreeSet::new();
    while let Some(manifest) = pending.pop_first() {
        let metadata = workspace_metadata(manifest.parent().ok_or("manifest has no directory")?, cargo, toolchain)?;
        let root = canonical(&Path::new(metadata.get("workspace_root").text()).join("Cargo.toml"))?;
        pending.remove(&root);
        for package in metadata.get("packages").items() {
            pending.remove(&canonical(Path::new(package.get("manifest_path").text()))?);
        }
        let manifest = root.strip_prefix(&tree).map_err(named(&root))?;
        workspaces.insert(manifest.to_owned());
    }
    Ok(workspaces.into_iter().collect())
}

/// Compare cold and warm fetches for the upstream workspaces and their native import.
fn fetch(name: &str, runs: usize, sr: &Path, summary: &mut Summary) -> Result<(), String> {
    let dir = bench::checkout(name)?;
    let toolchain = bench::project_toolchain(&dir)?;
    let cargo = cargo_binary(&toolchain)?;
    let compiler = sr_toolchain(&cargo, &toolchain);
    let mut work = scratch(&format!("fetch-{name}"))?;
    bench::with_trees(&dir, 2, bench::Checkout::Worktree, |trees| {
        let [cargo_tree, sr_tree] = trees else {
            return Err("two worktrees".to_owned());
        };
        let import = sr_command(
            sr,
            sr_tree,
            (&work.join("import"), &compiler),
            &["--format", "json", "import"],
        );
        let (_, output, _) = ran(&import, FETCH, true)?;
        let manifests = fetch_manifests(cargo_tree, &cargo, &toolchain, &output)?;
        let (first, rest) = manifests.split_first().ok_or("no upstream Cargo workspace for fetch")?;
        println!("{name} fetch: upstream manifests {manifests:?}");
        let fetch = |home: &Path, manifest: &Path| {
            let mut command = cargo_command(
                &cargo,
                &toolchain,
                cargo_tree,
                home,
                &["fetch", "--locked", "--manifest-path"],
            );
            command.arg(manifest);
            command
        };
        let measured = |home: &Path| {
            let cost = timed(&fetch(home, first), FETCH)?;
            rest.iter().try_fold(cost, |cost, manifest| {
                Ok(cost.then(timed(&fetch(home, manifest), FETCH)?))
            })
        };
        let (mut turns, mut warm) = (Turns::of("cargo"), Turns::of("cargo"));
        let (mut archives, mut indexed) = (0, 0);
        for index in 0..runs {
            let mut trial = scratch(&format!("fetch-{name}-{index}"))?;
            let (home, store) = (trial.join("home"), trial.join("store"));
            turns.turn(
                index,
                || measured(&home),
                || {
                    timed(
                        &sr_command(sr, sr_tree, (&store, &compiler), &["fetch", "--locked"]),
                        FETCH,
                    )
                },
            )?;
            // Each tool now sees the archives from Cargo's completed fetch. subrosa starts with an empty store.
            warm.turn(
                index,
                || measured(&home),
                || {
                    let store = trial.join("warm-archives");
                    let mut command = sr_command(sr, sr_tree, (&store, &compiler), &["fetch", "--locked"]);
                    timed(command.env("CARGO_HOME", &home), FETCH)
                },
            )?;
            // Each tree of the store came from one archive, and the store notes each index file that subrosa fetched.
            archives = (fs::read_dir(store.join("src-v1")).into_iter().flatten().flatten())
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .count();
            indexed = count(&store.join("fetches-v1"));
            trial.keep = false;
        }
        let home = work.join("home-count");
        let (mut requests, mut connections) = (0, 0);
        for manifest in manifests {
            let counts = curl_counts(fetch(&home, &manifest))?;
            requests += counts.0;
            connections += counts.1;
        }
        summary.gate(&turns, format!("{name} fetch"), 1);
        summary.publish(&warm, format!("{name} fetch with warm Cargo archives"));
        println!(
            "{name} fetch: cargo {requests} requests, {connections} connections | subrosa {archives} archives, {indexed} \
             index files"
        );
        Ok(())
    })?;
    work.keep = false;
    Ok(())
}

/// A fresh lock of the corpus project `name` by Cargo and by subrosa, each with empty caches and no lock file.
fn lock(name: &str, runs: usize, sr: &Path, tracing: bool, summary: &mut Summary) -> Result<(), String> {
    let dir = bench::checkout(name)?;
    let toolchain = bench::project_toolchain(&dir)?;
    let cargo = cargo_binary(&toolchain)?;
    let compiler = sr_toolchain(&cargo, &toolchain);
    let mut work = scratch(&format!("lock-{name}"))?;
    bench::with_trees(&dir, 2, bench::Checkout::Worktree, |trees| {
        let [cargo_tree, sr_tree] = trees else {
            return Err("two worktrees".to_owned());
        };
        // The import, once and outside the measure, writes the manifests of subrosa.
        step(
            &format!("{name}: sr import"),
            &mut sr_command(sr, sr_tree, (&work.join("import"), &compiler), &["import"]),
        )?;
        let mut domains = vec![(cargo_tree.clone(), "subrosa.lock")];
        // The importer maps an independent cargo-fuzz workspace to the native fuzz domain.
        let fuzz = crate::manifest::read(&sr_tree.join("subrosa.toml"), |doc| {
            Ok(crate::manifest::keyed(doc.table(doc.root(), "domains"), "domains")?
                .is_some_and(|domains| doc.get(domains, "fuzz").is_some()))
        })?;
        if fuzz {
            domains.push((cargo_tree.join("fuzz"), "subrosa.fuzz.lock"));
        }
        let generate = |dir: &Path, home: &Path| cargo_command(&cargo, &toolchain, dir, home, &["generate-lockfile"]);
        let clear = |path: &Path| match fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(named(path)(error)),
            _ => Ok(()),
        };
        let (mut turns, mut fetched) = (Turns::of("cargo"), 0);
        for index in 0..runs {
            let mut trial = scratch(&format!("lock-{name}-{index}"))?;
            let (home, store) = (trial.join("home"), trial.join("store"));
            for (dir, file) in &domains {
                clear(&dir.join("Cargo.lock"))?;
                clear(&sr_tree.join(file))?;
            }
            let mut command = sr_command(sr, sr_tree, (&store, &compiler), &["lock"]);
            if tracing {
                command.arg("--trace").arg(work.join(format!("{index}.json")));
            }
            turns.turn(
                index,
                || {
                    let mut cost = timed(&generate(cargo_tree, &home), FETCH)?;
                    for (dir, _) in domains.iter().skip(1) {
                        cost = cost.then(timed(&generate(dir, &home), FETCH)?);
                    }
                    Ok(cost)
                },
                || timed(&command, FETCH),
            )?;
            for (_, file) in &domains {
                let path = sr_tree.join(file);
                let bytes = fs::read(&path).map_err(named(&path))?;
                println!(
                    "{name} lock: native {index} {file} {}",
                    Sha256::of(&bytes).hex().digits(64)
                );
                if tracing {
                    let trace = file.replacen("subrosa", &index.to_string(), 1);
                    fs::copy(&path, work.join(trace)).map_err(named(&path))?;
                }
            }
            // The store notes each index file that subrosa fetched.
            fetched = count(&store.join("fetches-v1"));
            trial.keep = false;
        }
        let (mut requests, mut connections) = (0, 0);
        let mut packages = BTreeSet::new();
        for (dir, file) in &domains {
            let selected = archives(dir)?;
            let [cargo_only, sr_only] = lock_difference(&selected, &sr_tree.join(file))?;
            for (side, versions) in [("cargo", &cargo_only), ("sr", &sr_only)] {
                for version in versions {
                    println!("{name} lock {file}: only {side}: {version}");
                }
            }
            packages.extend(selected.into_iter().map(|(_, name, _)| name));
            clear(&dir.join("Cargo.lock"))?;
            let (gets, opens) = curl_counts(generate(dir, &work.join("home-count")))?;
            requests += gets;
            connections += opens;
        }
        summary.gate(&turns, format!("{name} lock"), 1);
        println!(
            "{name} lock: cargo {requests} requests, {connections} connections | subrosa {fetched} index files | \
             the Cargo locks hold {} crates.io package names",
            packages.len()
        );
        Ok(())
    })?;
    if tracing {
        println!("{name} lock: diagnostic traces and locks in {}", work.display());
    } else {
        work.keep = false;
    }
    Ok(())
}

/// The workflow `verb` of corpus project `name`: cold, warm, a clean rebuild (`build`), and a one-line edit of its leaf
/// file ([`edit_file`]), in each mode that the verb and the base tool take ([`MODES`]). `test` adds Nextest and a warm
/// run with no result reuse.
fn workflow(
    name: &str,
    runs: usize,
    (sr, base): (&Path, &Base),
    (verb, profile): (&str, Option<&str>),
    summary: &mut Summary,
) -> Result<(), String> {
    let against_cargo = matches!(base, Base::Cargo);
    if verb == "coverage" && !against_cargo {
        return Err("lab coverage compares with cargo llvm-cov alone".to_owned());
    }
    // Wasmtime's workspace also contains a WebAssembly-only adapter. Its documented native build selects the CLI.
    let scope: &[&str] = if name == "wasmtime" && verb == "build" {
        &["-p", "wasmtime-cli"]
    } else {
        &["--workspace"]
    };
    let dir = bench::checkout(name)?;
    let channel = bench::project_toolchain(&dir)?;
    let edit = edit_file(name);
    // The tools that join a measure against Cargo: sccache for a clean rebuild, Nextest for tests, and cargo-llvm-cov,
    // which `cargo llvm-cov` runs.
    let companions = against_cargo && !summary.quick;
    let mut found = |role: &'static str, wanted: bool| {
        let path = wanted.then(|| process::found(role)).flatten();
        match &path {
            Some(path) => summary.version(role, path).map(drop)?,
            None if wanted => println!("{name} {verb}: no {role} on the PATH, so no measure of it"),
            None => {}
        }
        Ok::<_, String>(path)
    };
    let sccache = found("sccache", verb == "build" && companions && profile.is_none())?;
    let nextest = found("cargo-nextest", verb == "test" && companions)?;
    if found("cargo-llvm-cov", verb == "coverage")?.is_none() && verb == "coverage" {
        return Err("lab coverage needs cargo-llvm-cov on the PATH".to_owned());
    }
    let mut work = scratch(&format!("{verb}-{name}"))?;
    bench::with_trees(&dir, 2, base.checkout(), |trees| {
        let [base_tree, sr_tree] = trees else {
            return Err("two worktrees".to_owned());
        };
        if dir.join(".gitmodules").try_exists().map_err(named(&dir))? {
            for tree in trees {
                bench::git(tree, &["submodule", "update", "--init", "--recursive", "--depth", "1"])?;
            }
        }
        let toolchain = toolchain_of(base, &channel)?;
        let cargo = cargo_binary(&toolchain)?;
        bench::prepare_components(name, &dir, &toolchain, verb == "check")?;
        summary.version("cargo", &cargo)?;
        let compiler = sr_toolchain(&cargo, &channel);
        println!("{name} {verb}: compiler {toolchain}");
        let imported = imports(name, (sr, base), trees, (&work.join("import"), &compiler))?;
        // Each verb that builds dependencies takes both modes. Blaze takes no overrides of Cargo.
        let both = !summary.quick
            && profile.is_none()
            && matches!(verb, "build" | "check" | "test")
            && !matches!(base, Base::Blaze(_));
        let modes = if both { &MODES[..] } else { &MODES[..1] };
        for &(mode, config, native) in modes {
            let texts: Vec<(&PathBuf, String)> = (imported.iter())
                .map(|(manifest, text)| {
                    (
                        manifest,
                        if native {
                            native_dependencies(text)
                        } else {
                            text.clone()
                        },
                    )
                })
                .collect();
            for (manifest, text) in &texts {
                write(manifest, text)?;
            }
            let tool = base.name();
            let (mut cold, mut warm, mut edited) = (Turns::of(tool), Turns::of(tool), Turns::of(tool));
            let (mut rebuilt, mut cached) = (Turns::of(tool), Turns::of("cargo+sccache"));
            let (mut again, mut tested) = (Turns::of(tool), [(); 3].map(|()| Turns::of("cargo-nextest")));
            let mut tests = None;
            for index in 0..runs {
                let mut trial = scratch(&format!("{verb}-{name}-{mode}-{index}"))?;
                let lcov = trial.join("lcov.info").display().to_string();
                let mut args = match verb {
                    "coverage" => vec!["llvm-cov", "--lcov", "--output-path", &lcov],
                    _ => vec![verb],
                };
                args.push("--locked");
                args.extend_from_slice(scope);
                if matches!(verb, "test" | "coverage") {
                    args.push("--no-fail-fast");
                }
                args.extend_from_slice(config);
                let mut sr_args = if verb == "coverage" {
                    vec!["test", "--coverage", "lcov", "--locked"]
                } else {
                    vec![verb, "--locked"]
                };
                sr_args.extend_from_slice(scope);
                let (mut base_run, base_target) =
                    base.command((&cargo, &toolchain, &compiler), (base_tree, &trial), (&args, &sr_args));
                let (mut sr_run, sr_target) = (
                    sr_command(sr, sr_tree, (&trial.join("store"), &compiler), &sr_args),
                    sr_tree.join("target"),
                );
                if let Some(profile) = profile {
                    base_run.args(["--profile", profile]);
                    sr_run.args(["--profile", profile]);
                }
                base.prepare(&trial, base_tree)?;
                let base_timed = || timed(&base_run, BUILD);
                let sr_timed = || timed(&sr_run, BUILD);
                if let Some(target) = &base_target {
                    remove_tree(target)?;
                }
                remove_tree(&sr_target)?;
                cold.turn(index, base_timed, sr_timed)?;
                base.held(&trial)?;
                if profile.is_some() {
                    base.release(base_tree, &trial)?;
                    trial.keep = false;
                    continue;
                }
                warm.turn(index, base_timed, sr_timed)?;
                if let Some(nextest) = &nextest {
                    let nextest = || run_nextest(nextest, (&cargo, &toolchain), (base_tree, &trial), config);
                    // A cold run of Nextest pairs with the cold run of subrosa of this turn.
                    tested[0].push(nextest()?.0, cold.sr[index]);
                    tested[1].turn(
                        index,
                        || {
                            nextest().map(|(cost, count)| {
                                tests = count;
                                cost
                            })
                        },
                        sr_timed,
                    )?;
                }
                if verb == "test" {
                    // A warm run of each test: subrosa reuses no result, as each base tool does. Its first run after the
                    // change of the manifest is outside the measure.
                    for (manifest, text) in &texts {
                        write(manifest, without_reuse(text))?;
                    }
                    sr_timed()?;
                    again.turn(index, base_timed, sr_timed)?;
                    if let Some(nextest) = &nextest {
                        let nextest = || run_nextest(nextest, (&cargo, &toolchain), (base_tree, &trial), config);
                        tested[2].turn(index, || nextest().map(|(cost, _)| cost), sr_timed)?;
                    }
                    for (manifest, text) in &texts {
                        write(manifest, text)?;
                    }
                }
                if verb == "build"
                    && let Some(base_target) = &base_target
                {
                    // A clean rebuild: `target/` goes, and the store or the cache stays warm.
                    let clean =
                        |target: &Path, command: &Command| remove_tree(target).and_then(|()| timed(command, BUILD));
                    rebuilt.turn(index, || clean(base_target, &base_run), || clean(&sr_target, &sr_run))?;
                    if let Some(sccache) = &sccache {
                        let server = Sccache::start(sccache, &trial)?;
                        let mut cargo_cached = cargo_command(&cargo, &toolchain, base_tree, &trial.join("home"), &args);
                        cargo_cached.env("CARGO_TARGET_DIR", trial.join("target-sccache"));
                        server.wrap(&mut cargo_cached);
                        // The first build fills the cache, and only the second build is measured.
                        timed(&cargo_cached, BUILD)?;
                        // The server of sccache runs each compile, outside the tree of Cargo, so the tree gives no
                        // CPU time of the compiles.
                        let target = trial.join("target-sccache");
                        let measured = || {
                            clean(&target, &cargo_cached).map(|cost| Cost {
                                cpu: None,
                                memory: process::Memory::default(),
                                ..cost
                            })
                        };
                        cached.turn(index, measured, || clean(&sr_target, &sr_run))?;
                        let counts = server.counts()?;
                        println!("{name} clean rebuild with a warm cache, {mode}, trial {index}: {counts}");
                        server.stop()?;
                    }
                }
                if let Some(file) = &edit {
                    let after_edit = |tree: &Path, command: &Command| {
                        let path = tree.join(file);
                        let text = fs::read(&path).map_err(named(&path))?;
                        let mut changed = text.clone();
                        changed.extend_from_slice(format!("\n// lab edit {index}\n").as_bytes());
                        write(&path, changed)?;
                        let cost = timed(command, BUILD);
                        write(&path, text)?;
                        cost
                    };
                    edited.turn(
                        index,
                        || after_edit(base_tree, &base_run),
                        || after_edit(sr_tree, &sr_run),
                    )?;
                }
                base.release(base_tree, &trial)?;
                trial.keep = false;
            }
            if let Some(profile) = profile {
                let package = scope.get(1).copied().unwrap_or(name);
                summary.publish(&cold, format!("{package} cold build, {profile}"));
                continue;
            }
            summary.gate(&cold, format!("{name} cold {verb}, {mode}"), 1);
            match verb {
                "build" | "check" => summary.gate(&warm, format!("{name} warm no-op {verb}, {mode}"), base.floor(10)),
                _ => summary.gate(&warm, format!("{name} warm {verb}, {mode}"), 1),
            }
            if !rebuilt.base.is_empty() {
                // Equal work needs equal cache state (overview §16.2), so plain Cargo is a published number, not a gate.
                let what = format!("{name} clean rebuild, {mode}");
                if against_cargo {
                    summary.publish(&rebuilt, what);
                } else {
                    summary.gate(&rebuilt, what, 1);
                }
                if sccache.is_some() {
                    summary.gate(&cached, format!("{name} clean rebuild with a warm cache, {mode}"), 1);
                }
            }
            if verb == "test" {
                summary.gate(&again, format!("{name} warm test with no reuse, {mode}"), 1);
            }
            if nextest.is_some() {
                let [cold, warm, again] = &tested;
                summary.gate(cold, format!("{name} cold test, {mode}"), 1);
                summary.gate(warm, format!("{name} warm test, {mode}"), 1);
                summary.gate(again, format!("{name} warm test with no reuse, {mode}"), 1);
                if let Some(count) = tests.filter(|&count| count > 0) {
                    let each =
                        |costs: &[Cost]| median(costs.iter().map(|cost| cost.wall).collect()) * 1e3 / count as f64;
                    println!(
                        "{name} warm test with no reuse, {mode}: {count} tests of Nextest, {:.3} ms each for Nextest, \
                         {:.3} ms each for sr",
                        each(&again.base),
                        each(&again.sr)
                    );
                }
            }
            if edit.is_some() {
                summary.gate(&edited, format!("{name} edit, {verb}, {mode}"), 1);
            }
        }
        Ok(())
    })?;
    work.keep = false;
    Ok(())
}

/// Use the project's compiler unless the comparison tool supplies its own.
fn toolchain_of(base: &Base, channel: &str) -> Result<String, String> {
    // Forge and Flint load the plugin of the toolchain that the manifest of their archive names.
    if let Base::Own { name, path, .. } = base {
        let manifest = (path.parent().and_then(Path::parent))
            .ok_or_else(|| format!("{name} is outside its archive"))?
            .join("manifest.json");
        let toolchain = Json::parse(&read(&manifest)?)?.get("rustc_toolchain").text().to_owned();
        if toolchain.is_empty() {
            return Err(format!("{} names no rustc_toolchain", manifest.display()));
        }
        println!("{name} builds with {toolchain}");
        return Ok(toolchain);
    }
    let Base::Blaze(blaze) = base else {
        return Ok(channel.to_owned());
    };
    let text = run::output(Command::new(blaze).arg("toolchain"))?;
    let pin = (text.split_once("Rust "))
        .and_then(|(_, rest)| rest.split([')', ',', ' ', '\n']).next())
        .filter(|pin| pin.starts_with("nightly-"))
        .ok_or_else(|| format!("unrecognized Blaze toolchain: {text}"))?;
    println!("blaze builds with {pin}");
    Ok(pin.to_owned())
}

/// The file of the one-line edit of `name`: the leaf file of its corpus entry, or the last member of a generated
/// workspace, which no member depends on.
fn edit_file(name: &str) -> Option<String> {
    let corpus = bench::CORPUS.iter().find(|project| project.name == name);
    match corpus {
        Some(project) => project.edit.map(str::to_owned),
        None => {
            let shape = bench::GENERATED.iter().find(|shape| shape.name() == name)?;
            Some(format!("crates/{}/src/lib.rs", fixtures::name(shape.members - 1)))
        }
    }
}

/// The root manifest `text` with `[test] reuse = false`, so subrosa runs each test again, as each base tool does.
fn without_reuse(text: &str) -> String {
    const TABLE: &str = "\n[test]\n";
    match text.find(TABLE) {
        Some(at) => {
            let (head, tail) = text.split_at(at + TABLE.len());
            format!("{head}reuse = false\n{tail}")
        }
        None => format!("{text}\n[test]\nreuse = false\n"),
    }
}

/// `cargo nextest run` of each member in `tree`, then `cargo test --doc`, because Nextest runs no doctest, as one cost.
/// Each has its own home and target directory in `trial`, so a cold run of Nextest downloads and builds as Cargo does.
/// Gives the count of tests that Nextest ran, from its summary line.
fn run_nextest(
    nextest: &Path,
    (cargo, toolchain): (&Path, &str),
    (tree, trial): (&Path, &Path),
    config: &[&str],
) -> Result<(Cost, Option<usize>), String> {
    let (home, target) = (trial.join("home-nextest"), trial.join("target-nextest"));
    let mut run = Command::new(nextest);
    (run.args(["nextest", "run", "--locked", "--workspace", "--no-fail-fast"]))
        .args(config)
        .current_dir(tree);
    bench::plain_cargo(&mut run, toolchain)
        .env("CARGO", cargo)
        .env("CARGO_HOME", &home)
        .env("CARGO_TARGET_DIR", &target);
    let (tests, _, stderr) = ran(&run, BUILD, false)?;
    let args = ["test", "--doc", "--locked", "--workspace", "--no-fail-fast"];
    let mut doc = cargo_command(cargo, toolchain, tree, &home, &args);
    doc.args(config).env("CARGO_TARGET_DIR", &target);
    let doctests = timed(&doc, BUILD)?;
    // The last line of Nextest: `Summary [<time>] <count> tests run: ...`.
    let count = stderr.lines().rev().find_map(|line| {
        let (count, tail) = line.split_once("] ")?.1.split_once(' ')?;
        (tail.starts_with("tests run") || tail.starts_with("test run")).then(|| count.parse().ok())?
    });
    Ok((tests.then(doctests), count))
}

impl Cost {
    /// Writes the raw CPU, memory, and wall measurements for both paired and individual trials.
    fn write_fields(&self, w: &mut Writer) {
        w.key("wall_ns");
        w.u64(nanoseconds(self.wall));
        w.key("cpu_counter");
        if self.cpu.is_some() {
            w.string(self.cpu_counter);
        } else {
            w.null();
        }
        w.key("cpu_ns");
        match self.cpu {
            Some(cpu) => w.u64(nanoseconds(cpu)),
            None => w.null(),
        }
        w.key("peak_bytes");
        if self.memory.measure == subrosa::format::admission::Measure::Unknown {
            w.null();
        } else {
            w.u64(self.memory.peak);
        }
        w.key("memory");
        let source = match self.memory.measure {
            subrosa::format::admission::Measure::ResidentSample if cfg!(target_os = "macos") => {
                "darwin-physical-footprint-sample"
            }
            subrosa::format::admission::Measure::ResidentSample => "linux-anonymous-shared-swap-sample",
            measure => measure.name(),
        };
        w.string(source);
        if self.memory.measure == subrosa::format::admission::Measure::ResidentSample {
            w.key("sample_interval_ns");
            w.u64(u64::try_from(process::SAMPLING.as_nanos()).expect("the sampling interval fits u64"));
        }
    }

    /// The cost of this run and then of `next`: the sum of the times, and the larger peak.
    fn then(self, next: Self) -> Self {
        Self {
            wall: self.wall + next.wall,
            cpu: if self.cpu_counter == next.cpu_counter {
                self.cpu.zip(next.cpu).map(|(first, second)| first + second)
            } else {
                None
            },
            cpu_counter: self.cpu_counter,
            host: self.host.zip(next.host).and_then(|(a, b)| {
                Some(Counters {
                    received: a.received.checked_add(b.received)?,
                    opens: a.opens.checked_add(b.opens)?,
                    retransmits: a.retransmits.checked_add(b.retransmits)?,
                })
            }),
            device_written: self
                .device_written
                .zip(next.device_written)
                .and_then(|(a, b)| a.checked_add(b)),
            memory: if self.memory.measure != next.memory.measure {
                process::Memory::default()
            } else if next.memory.peak > self.memory.peak {
                next.memory
            } else {
                self.memory
            },
        }
    }
}

/// The edit loop of corpus project `name`, which [`EDITS`] holds, with the dependency settings that `sr import` keeps.
fn edit_loop(name: &str, runs: usize, (sr, base): (&Path, &Base), summary: &mut Summary) -> Result<(), String> {
    let (_, edits) = (EDITS.iter())
        .find(|(project, _)| *project == name)
        .ok_or_else(|| format!("lab edit: {name} has no edits"))?;
    let dir = bench::checkout(name)?;
    let channel = bench::project_toolchain(&dir)?;
    let mut work = scratch(&format!("edit-{name}"))?;
    bench::with_trees(&dir, 2, base.checkout(), |trees| {
        let [base_tree, sr_tree] = trees else {
            return Err("two worktrees".to_owned());
        };
        let toolchain = toolchain_of(base, &channel)?;
        let cargo = cargo_binary(&toolchain)?;
        bench::prepare_components(name, &dir, &toolchain, false)?;
        summary.version("cargo", &cargo)?;
        let compiler = sr_toolchain(&cargo, &channel);
        println!("{name} edit: compiler {toolchain}");
        imports(name, (sr, base), trees, (&work.join("import"), &compiler))?;
        let args = ["build", "--locked", "--workspace"];
        let (base_run, _) = base.command((&cargo, &toolchain, &compiler), (base_tree, &work), (&args, &args));
        let sr_run = sr_command(sr, sr_tree, (&work.join("store"), &compiler), &args);
        base.prepare(&work, base_tree)?;
        timed(&base_run, BUILD)?;
        base.held(&work)?;
        timed(&sr_run, BUILD)?;
        for &(kind, file, after, text) in edits {
            let path = |tree: &Path| tree.join(file);
            let original = fs::read_to_string(path(base_tree)).map_err(|error| format!("{file}: {error}"))?;
            let at = match after {
                Some(line) => original.find(line).map(|at| at + line.len()),
                None => Some(original.len()),
            };
            let at = at.ok_or_else(|| format!("{file} has no line {after:?}"))?;
            // Edit `n` of `tree`, then a build of it.
            let build = |tree: &Path, command: &Command, n: usize| {
                let (head, tail) = original.split_at(at);
                let edited = format!("{head}{}{tail}", text.replace('#', &n.to_string()));
                fs::write(path(tree), edited).map_err(|error| format!("{file}: {error}"))?;
                timed(command, BUILD)
            };
            build(base_tree, &base_run, 0)?;
            build(sr_tree, &sr_run, 0)?;
            let mut turns = Turns::of(base.name());
            for index in 0..runs {
                turns.turn(
                    index,
                    || build(base_tree, &base_run, index + 1),
                    || build(sr_tree, &sr_run, index + 1),
                )?;
            }
            for tree in [base_tree, sr_tree] {
                fs::write(path(tree), &original).map_err(|error| format!("{file}: {error}"))?;
            }
            summary.gate(&turns, format!("{name} {kind} edit"), 1);
        }
        base.release(base_tree, &work)
    })?;
    work.keep = false;
    Ok(())
}

/// The worktrees of each tool for each project in `lab worktree`.
const TREES: usize = 5;

/// The changes of the second worktree in `lab worktree`, in order: two edits, then the undo of both.
const CHANGES: [&str; 3] = ["first edit in a new worktree", "edit again", "undo"];

/// The two frozen body edits of ripgrep and the expected line in its output after each step.
const WORKTREE_EDITS: [&str; 2] = ["ripgrep-leaf.patch", "ripgrep-leaf-next.patch"];
const WORKTREE_OUTPUT: [&str; 3] = ["1 lines with matches", "1 matching lines", "1 matched lines"];
const WORKTREE_RUN: &[&str] = &[
    "-p",
    "ripgrep",
    "--bin",
    "rg",
    "--",
    "--no-config",
    "-j1",
    "--stats",
    "-N",
    "-I",
    "--color",
    "never",
    "needle",
    "upgrade-input.txt",
];

/// Applies one pinned edit in a fixture or reverses it to recover the preceding revision.
fn worktree_patch(tree: &Path, edit: &str, reverse: bool) -> Result<(), String> {
    let mut command = run::git(tree);
    command.arg("apply");
    if reverse {
        command.arg("--reverse");
    }
    command.arg(root().join("benches/upgrade/edits").join(edit));
    step(edit, &mut command)
}

/// The worktree workload for the projects `names`, which each need an edit file ([`edit_file`]). In each
/// trial, each tool keeps one state for all its worktrees of all the projects: Cargo one home and the `target/` of
/// each worktree, Cargo with sccache also the cache of its server, Mr. Boxington and Mitts their caches,
/// huacnlee/cargo its home, and subrosa one store. So a second project builds with the state that the first left. For each project, in turns:
///
/// 1. [`TREES`] fresh worktrees of one commit build in turn.
/// 2. The second worktree takes the [`CHANGES`]. The first edit in a new worktree has a line of its own. subrosa can
///    seed the compiler from another worktree. Cargo retains the incremental state of its build in this worktree.
/// 3. The first worktree switches to a new commit, which builds outside the measure, and back to the built one.
/// 4. The first worktree builds again from an empty `target/`.
///
/// Against Cargo, Cargo with sccache joins each turn when sccache is on the `PATH`. The bytes of a tool are those of
/// its `target/` directories and of its state: their logical bytes, their allocated blocks with each hard link once,
/// and the bytes that the volume lost over the runs of the tool. Only the last counts a clone once, and each other
/// writer of the host moves it. The allocated bytes of plain Cargo against those of subrosa are a gate with the floor 2
/// (the v0.1 spec: at most half the bytes of the combined `target/` directories).
fn worktree(
    names: &[&str],
    (runs, observed): (usize, bool),
    (sr, base): (&Path, &Base),
    summary: &mut Summary,
) -> Result<(), String> {
    if matches!(base, Base::Blaze(_)) {
        return Err("lab worktree measures no Blaze".to_owned());
    }
    if observed && (names != ["ripgrep"] || !matches!(base, Base::Cargo | Base::Sr(_))) {
        return Err("lab worktree-edit takes ripgrep with Cargo or another sr".to_owned());
    }
    let toolchain = run::pinned_toolchain()?.channel;
    let cargo = cargo_binary(&toolchain)?;
    summary.version("cargo", &cargo)?;
    let sccache = (!observed && !summary.quick && matches!(base, Base::Cargo))
        .then(|| process::found("sccache"))
        .flatten();
    if let Some(sccache) = &sccache {
        summary.version("sccache", sccache)?;
    }
    let projects = (names.iter())
        .map(|&name| {
            let dir = bench::checkout(name)?;
            let channel = bench::project_toolchain(&dir)?;
            let edit = edit_file(name).ok_or_else(|| format!("lab worktree: {name} has no edit file"))?;
            Ok((name, dir, sr_toolchain(&cargo, &channel), edit))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let dirs: Vec<PathBuf> = projects.iter().map(|(_, dir, ..)| dir.clone()).collect();
    let mut tools = vec![base.name()];
    if sccache.is_some() {
        tools.push("cargo+sccache");
    }
    tools.push("sr");
    let ours = tools.len() - 1;
    let trees_per_tool = if observed || summary.quick { 2 } else { TREES };
    // Each step of a project, with the floor of its gate against plain Cargo and against each other tool. Equal work
    // needs equal cache state, so a first build and a build from an empty `target/` of plain Cargo are published numbers.
    let mut steps: Vec<(String, Option<u32>, Option<u32>)> = (1..=trees_per_tool)
        .map(|n| {
            (
                format!("worktree {n} build"),
                (n == 2).then_some(10),
                (n == 2).then_some(1),
            )
        })
        .collect();
    steps.extend(CHANGES.map(|change| (format!("worktree 2, {change}"), Some(1), Some(1))));
    if !observed {
        steps.push((
            "worktree 1, branch switch to a built commit".to_owned(),
            Some(10),
            Some(1),
        ));
        steps.push(("worktree 1, build from an empty target/".to_owned(), None, Some(1)));
    }
    let mut turns: Vec<Vec<Vec<Turns>>> = (projects.iter())
        .map(|_| {
            steps
                .iter()
                .map(|_| tools[..ours].iter().map(|tool| Turns::of(tool)).collect())
                .collect()
        })
        .collect();
    let mut held = Vec::new();
    for index in 0..runs {
        let mut trial = scratch(&format!("worktree-{index}"))?;
        let server = sccache
            .as_ref()
            .map(|sccache| Sccache::start(sccache, &trial))
            .transpose()?;
        // The bytes that the volume lost over the runs of each tool.
        let lost: Vec<Cell<i128>> = tools.iter().map(|_| Cell::new(0)).collect();
        let available = || subrosa::sys::fs::free(&trial).map(|(_, available)| i128::from(available));
        let measured = |tool: usize, command: &Command, label: &str| {
            let before = available().map_err(|error| error.to_string())?;
            let cost = if observed {
                let (cost, stdout, _) = ran(command, BUILD, true)?;
                let expected = [
                    "needle lower",
                    "",
                    "1 matches",
                    label,
                    "1 files contained matches",
                    "1 files searched",
                    "13 bytes printed",
                    "13 bytes searched",
                ];
                let mut lines = stdout.lines();
                let duration = |line: Option<&str>, suffix| {
                    line.and_then(|line| line.strip_suffix(suffix))
                        .and_then(|seconds| seconds.parse::<f64>().ok())
                        .is_some_and(|seconds| seconds.is_finite() && seconds >= 0.0)
                };
                if !lines.by_ref().take(expected.len()).eq(expected)
                    || !duration(lines.next(), " seconds spent searching")
                    || !duration(lines.next(), " seconds total")
                    || lines.next().is_some()
                {
                    return Err(format!("expected {expected:?}, got {stdout:?}"));
                }
                cost
            } else {
                timed(command, BUILD)?
            };
            let after = available().map_err(|error| error.to_string())?;
            lost[tool].set(lost[tool].get() + before - after);
            // The server of sccache runs each compile outside the tree of Cargo, so the combined CPU time and peak are unavailable.
            Ok::<_, String>(if tools[tool] == "cargo+sccache" {
                Cost {
                    cpu: None,
                    memory: process::Memory::default(),
                    ..cost
                }
            } else {
                cost
            })
        };
        let args = ["build", "--locked", "--workspace"];
        let observed_sr = |binary: &Path, tree: &Path, compiler: &[String], (store, admission): (&str, &str)| {
            let mut command = sr_command(
                binary,
                tree,
                (&trial.join(store), compiler),
                &[&["--offline", "run", "--locked", "--isolated"][..], WORKTREE_RUN].concat(),
            );
            // A short name: the socket of the service takes this path, and macOS gives a socket path 104 bytes.
            command.env("SUBROSA_ADMISSION", trial.join(admission));
            command
        };
        let command = |tool: usize, tree: &Path, compiler: &[String]| match (tools[tool], &server) {
            ("sr", _) if observed => observed_sr(sr, tree, compiler, ("store", "a1")),
            ("base", _) if observed && let Base::Sr(other) = base => {
                observed_sr(other, tree, compiler, ("base-store", "a0"))
            }
            ("cargo", _) if observed => cargo_command(
                &cargo,
                &toolchain,
                tree,
                &trial.join("home"),
                &[&["run", "--locked", "--offline"][..], WORKTREE_RUN].concat(),
            ),
            ("sr", _) => sr_command(sr, tree, (&trial.join("store"), compiler), &args),
            ("cargo+sccache", Some(server)) => {
                let mut command = cargo_command(&cargo, &toolchain, tree, &trial.join("home-sccache"), &args);
                server.wrap(&mut command);
                command
            }
            _ => {
                let (mut command, _) = base.command((&cargo, &toolchain, compiler), (tree, &trial), (&args, &args));
                command.env_remove("CARGO_TARGET_DIR");
                command
            }
        };
        let count = trees_per_tool * tools.len() + usize::from(!observed);
        worktrees_of(&dirs, count, &mut Vec::new(), &mut |trees| {
            for (project, ((name, _, compiler, edit), trees)) in projects.iter().zip(trees).enumerate() {
                // The worktrees of tool `tool` of this project.
                let of = |tool: usize| &trees[tool * trees_per_tool..(tool + 1) * trees_per_tool];
                // Each `sr` imports each of its worktrees outside the measure.
                for (tool, label) in tools.iter().enumerate() {
                    if observed {
                        for tree in of(tool) {
                            let cargo_manifest = tree.join("Cargo.toml");
                            let mut manifest = fs::OpenOptions::new()
                                .append(true)
                                .open(&cargo_manifest)
                                .map_err(named(&cargo_manifest))?;
                            manifest
                                .write_all(b"\n[profile.dev]\ndebug = 2\n")
                                .map_err(named(&cargo_manifest))?;
                            write(tree.join("upgrade-input.txt"), b"needle lower\n")?;
                        }
                    }
                    let binary = match (*label, base) {
                        ("sr", _) if observed => Some((sr, "store")),
                        ("base", Base::Sr(other)) if observed => Some((other.as_path(), "base-store")),
                        ("sr", _) => Some((sr, "import")),
                        (_, Base::Sr(other)) if tool == 0 => Some((other.as_path(), "base-import")),
                        _ => None,
                    };
                    if let Some((binary, store)) = binary {
                        for tree in of(tool) {
                            step(
                                &format!("{name}: {} import", binary.display()),
                                &mut sr_command(binary, tree, (&trial.join(store), compiler), &["import"]),
                            )?;
                        }
                        if observed {
                            step(
                                "fetch the observed worktree sources",
                                &mut sr_command(
                                    binary,
                                    &of(tool)[0],
                                    (&trial.join(store), compiler),
                                    &["fetch", "--locked"],
                                ),
                            )?;
                        }
                    } else if observed {
                        step(
                            "fetch the observed worktree sources",
                            &mut cargo_command(
                                &cargo,
                                &toolchain,
                                &of(tool)[0],
                                &trial.join("home"),
                                &["fetch", "--locked"],
                            ),
                        )?;
                    }
                }
                // Runs `change` then the build of `tree` of each tool, in the order of this trial, and keeps the turn as
                // step `at` of this project.
                let mut round = |at: usize, change: &dyn Fn(&Path) -> Result<(), String>, tree: usize| {
                    let mut costs = Vec::new();
                    for offset in 0..tools.len() {
                        let tool = (index + offset) % tools.len();
                        let tree = &of(tool)[tree];
                        change(tree)?;
                        let label = at
                            .checked_sub(trees_per_tool)
                            .and_then(|edit| WORKTREE_OUTPUT.get(edit))
                            .unwrap_or(&WORKTREE_OUTPUT[2]);
                        costs.push((tool, measured(tool, &command(tool, tree, compiler), label)?));
                    }
                    costs.sort_by_key(|&(tool, _)| tool);
                    for (tool, turns) in turns[project][at].iter_mut().enumerate() {
                        turns.push(costs[tool].1, costs[ours].1);
                    }
                    Ok::<_, String>(())
                };
                for tree in 0..trees_per_tool {
                    round(tree, &|_| Ok(()), tree)?;
                }
                base.held(&trial)?;
                if observed {
                    for (at, patch) in WORKTREE_EDITS.iter().enumerate() {
                        round(trees_per_tool + at, &|tree| worktree_patch(tree, patch, false), 1)?;
                    }
                    round(
                        trees_per_tool + 2,
                        &|tree| {
                            WORKTREE_EDITS
                                .iter()
                                .rev()
                                .try_for_each(|patch| worktree_patch(tree, patch, true))
                        },
                        1,
                    )?;
                } else {
                    let path = dirs[project].join(edit);
                    let original = read(&path)?;
                    let edited = |n: usize| format!("{original}\nconst _: u32 = {n};\n");
                    for (at, text) in [edited(1), edited(2), original.clone()].iter().enumerate() {
                        let write =
                            |tree: &Path| fs::write(tree.join(edit), text).map_err(|error| format!("{edit}: {error}"));
                        round(trees_per_tool + at, &write, 1)?;
                    }
                    // A commit of the first worktree of each tool, built outside the measure, then the switch back.
                    for tool in 0..tools.len() {
                        let tree = &of(tool)[0];
                        fs::write(tree.join(edit), edited(3)).map_err(|error| format!("{edit}: {error}"))?;
                        bench::git(tree, &["commit", "-q", "-m", "lab switch", "--", edit])?;
                        measured(tool, &command(tool, tree, compiler), WORKTREE_OUTPUT[2])?;
                    }
                    let back = |tree: &Path| bench::git(tree, &["checkout", "-q", "--detach", "HEAD~1"]);
                    round(trees_per_tool + CHANGES.len(), &back, 0)?;
                    round(
                        trees_per_tool + CHANGES.len() + 1,
                        &|tree| remove_tree(&tree.join("target")),
                        0,
                    )?;
                }
            }
            // The bytes of the `target/` of each worktree of each tool, and of its state.
            held.clear();
            for (tool, lost) in lost.iter().enumerate() {
                let mut paths: Vec<PathBuf> = (trees.iter())
                    .flat_map(|trees| {
                        trees[tool * trees_per_tool..(tool + 1) * trees_per_tool]
                            .iter()
                            .map(|tree| tree.join("target"))
                    })
                    .collect();
                paths.extend(match (tools[tool], base) {
                    ("sr", _) => Some(trial.join("store")),
                    ("cargo+sccache", _) => Some(trial.join("sccache")),
                    (_, Base::Sr(_)) => Some(trial.join("base-store")),
                    (_, Base::Mbx(_) | Base::Mitts { .. }) => Some(trial.join("cache")),
                    (_, Base::Own { .. }) => Some(trial.join("own")),
                    (_, Base::Fork { .. }) => Some(trial.join("home/targets")),
                    _ => None,
                });
                let measure = |paths: &[PathBuf]| subrosa::store::footprint(paths).map_err(|error| error.to_string());
                let size = measure(&paths)?;
                let home = match (tools[tool], base) {
                    ("sr", _) => "store.cargo-home",
                    ("cargo+sccache", _) => "home-sccache",
                    (_, Base::Sr(_)) => "base-store.cargo-home",
                    _ => "home",
                };
                paths.push(trial.join(home));
                let complete = measure(&paths)?;
                let mb = |bytes: f64| format!("{:.1} MB", bytes / 1e6);
                println!(
                    "{} worktree, trial {index}: {} {} logical, {} allocated, {} physical, {} lost by the volume",
                    names.join(" "),
                    tools[tool],
                    mb(size.logical as f64),
                    mb(size.allocated as f64),
                    mb(size.physical as f64),
                    mb(lost.get() as f64)
                );
                held.push((size, complete));
            }
            if !observed {
                for ((name, _, compiler, _), trees) in projects.iter().zip(trees) {
                    let faults: Vec<String> = check_warnings(
                        name,
                        (&tools, trees, trees_per_tool),
                        (&cargo, &toolchain, &trial),
                        |tool, tree| command(tool, tree, compiler),
                    )?
                    .into_iter()
                    .flatten()
                    .collect();
                    if !faults.is_empty() {
                        return Err(faults.join("\n"));
                    }
                }
            }
            Ok(())
        })?;
        if let Some(server) = server {
            server.stop()?;
        }
        // The service of an observed `sr` has its root in the trial, and Windows removes no root whose service runs.
        crate::scratch::end_services(&trial).map_err(named(&trial))?;
        trial.keep = false;
    }
    for ((name, ..), turns) in projects.iter().zip(&turns) {
        for ((step, cargo, other), turns) in steps.iter().zip(turns) {
            for turns in turns {
                let floor = if turns.name == "cargo" { *cargo } else { *other };
                let suffix = if observed { ", observed edit" } else { "" };
                let what = format!("{name} {step}{suffix}");
                match floor {
                    Some(floor) => summary.gate(turns, what, floor),
                    None => summary.publish(turns, what),
                }
            }
        }
    }
    for (tool, theirs) in held.iter().enumerate().take(ours) {
        let floor = (!observed && tools[tool] == "cargo").then_some(2);
        let suffix = if observed { ", observed edit" } else { "" };
        let what = format!("{} worktree workload, bytes{suffix}", names.join(" "));
        let sizes = [*theirs, held[ours]];
        summary.disk(
            what.clone(),
            (tools[tool], floor),
            sizes.map(|(size, _)| (size.logical, size.allocated)),
        );
        #[cfg(target_os = "macos")]
        summary.disk(
            format!("{what}, physical extents"),
            (tools[tool], floor),
            sizes.map(|(size, _)| (size.logical, size.physical)),
        );
        summary.disk(
            format!("{what}, physical bytes including home"),
            (tools[tool], None),
            sizes.map(|(_, size)| (size.logical, size.physical)),
        );
    }
    Ok(())
}

/// Times the affected build plan with and without explanations. A stock Cargo rebuild checks its workspace package selection.
fn since(name: &str, runs: usize, sr: &Path, summary: &mut Summary) -> Result<(), String> {
    let edit = edit_file(name).ok_or_else(|| format!("lab since: {name} has no edit file"))?;
    let dir = bench::checkout(name)?;
    let channel = bench::project_toolchain(&dir)?;
    let cargo = cargo_binary(&channel)?;
    summary.version("cargo", &cargo)?;
    let compiler = sr_toolchain(&cargo, &channel);
    let mut work = scratch(&format!("since-{name}"))?;
    bench::with_trees(&dir, 2, bench::Checkout::Worktree, |trees| {
        let [base_tree, sr_tree] = trees else {
            return Err("two worktrees".to_owned());
        };
        let store = work.join("store");
        let home = work.join("home");
        let stock = |args: &[&str]| cargo_command(&cargo, &channel, base_tree, &home, args);
        let project = (store.as_path(), compiler.as_slice());
        let build = ["build", "--workspace", "--locked"];
        let mut setup = Turns::of("cargo");
        setup.turn(
            0,
            || timed(&stock(&build), BUILD),
            || {
                let import = timed(&sr_command(sr, sr_tree, project, &["import"]), BUILD)?;
                // The detached import is the baseline. Both tools must report only the source edit that follows.
                bench::git(sr_tree, &["add", "--all"])?;
                let commit = [
                    "-c",
                    "core.hooksPath=.git/no-hooks",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    "Imported project",
                ];
                bench::git(sr_tree, &commit)?;
                Ok(import.then(timed(&sr_command(sr, sr_tree, project, &build), BUILD)?))
            },
        )?;
        for tree in trees {
            let path = tree.join(&edit);
            fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .and_then(|mut file| file.write_all(b"\n// lab since\n"))
                .map_err(named(&path))?;
        }
        let metadata = Json::parse(&run::output(&mut stock(&[
            "metadata",
            "--no-deps",
            "--locked",
            "--format-version",
            "1",
        ]))?)?;
        let members: BTreeMap<_, _> = metadata
            .get("packages")
            .items()
            .iter()
            .map(|p| (p.get("id").text(), p.get("name").text()))
            .collect();
        let mut rebuild = stock(&build);
        rebuild.arg("--message-format=json");
        let (_, messages, _) = ran(&rebuild, BUILD, true)?;
        let mut expected = BTreeSet::new();
        for message in messages.lines() {
            let row = Json::parse(message)?;
            if row.get("reason").text() == "compiler-artifact"
                && matches!(row.get("fresh"), Json::Bool(false))
                && let Some(name) = members.get(row.get("package_id").text())
            {
                expected.insert((*name).to_owned());
            }
        }
        if expected.is_empty() {
            return Err(format!("Cargo rebuilt no workspace package for the edit to {edit}"));
        }
        let args = ["--format", "json", "build", "--workspace", "--since", "HEAD", "--plan"];
        let plan = sr_command(sr, sr_tree, project, &args);
        let mut explained = sr_command(sr, sr_tree, project, &args);
        explained.arg("--explain");
        let measure = |command: &Command| {
            let (cost, output, _) = ran(command, BUILD, true)?;
            since_scope(&edit, &expected, &output)?;
            Ok(cost)
        };
        measure(&plan)?;
        measure(&explained)?;
        let mut turns = Turns::of("sr plan");
        for index in 0..runs {
            turns.turn(index, || measure(&plan), || measure(&explained))?;
        }
        summary.publish(&setup, format!("{name} prepare workspaces for affected build plans"));
        summary.publish(&turns, format!("{name} warm affected build plan, explanation off / on"));
        Ok(())
    })?;
    work.keep = false;
    Ok(())
}

/// Checks the edited path and the selected build roots against the workspace packages that Cargo recompiled.
fn since_scope(edit: &str, expected: &BTreeSet<String>, sr: &str) -> Result<(), String> {
    let mut changes = Vec::new();
    let mut chosen = BTreeSet::new();
    let mut captured = false;
    for line in sr.lines() {
        let row = Json::parse(line)?;
        match row.get("type").text() {
            "comparison" => {
                captured = matches!(&row, Json::Object(fields)
                if fields.iter().any(|(name, value)| name == "widened" && value.is_null()))
            }
            "change" => changes.push(row.get("path").text().to_owned()),
            // A root is a requested build target. The plan also retains each prerequisite of that target.
            "unit" if matches!(row.get("root"), Json::Bool(true)) => {
                chosen.insert(row.get("package").text().to_owned());
            }
            _ => {}
        }
    }
    if !captured || changes != [edit] || chosen.is_empty() {
        return Err(format!(
            "sr did not report a recorded build selection for the single edit to {edit}"
        ));
    }
    if &chosen != expected {
        return Err(format!(
            "affected build packages differ for {edit}: sr selected {chosen:?}, Cargo rebuilt {expected:?}"
        ));
    }
    Ok(())
}

/// Concurrent clients of the projects `names`: `clients` clients of each project start at once, cold, and the
/// measure takes them all ([`together`]). subrosa runs the clients of a project in one worktree, with one store for all
/// of them. Cargo runs them in one worktree with one target directory (shared target), then each in a worktree of its
/// own (separate targets). Another base tool runs each in a worktree of its own, with one state for all, as it serves
/// agents. One more cold build of one client of subrosa in each trial gives the ratio of all its clients to it (at
/// most 1.1 of the wall time and 1.05 of the CPU time, for the clients of one workspace). A check of a warning follows
/// each trial ([`check_warnings`]). `sr` must pass it. A control that fails it, as Cargo with one target directory for
/// all worktrees does, gives a published row with that fault in place of a gate.
fn agents(
    names: &[&str],
    (runs, clients): (usize, usize),
    (sr, base): (&Path, &Base),
    summary: &mut Summary,
) -> Result<(), String> {
    if matches!(base, Base::Blaze(_)) {
        return Err("lab agents measures no Blaze".to_owned());
    }
    let toolchain = run::pinned_toolchain()?.channel;
    let cargo = cargo_binary(&toolchain)?;
    summary.version("cargo", &cargo)?;
    let projects = (names.iter())
        .map(|&name| {
            let dir = bench::checkout(name)?;
            let channel = bench::project_toolchain(&dir)?;
            Ok((name, dir, sr_toolchain(&cargo, &channel)))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let dirs: Vec<PathBuf> = projects.iter().map(|(_, dir, _)| dir.clone()).collect();
    let tools: &[&str] = match base {
        Base::Cargo if summary.quick => &["cargo (separate targets)", "sr"],
        Base::Cargo => &["cargo (shared target)", "cargo (separate targets)", "sr"],
        _ => &[base.name(), "sr"],
    };
    let mut work = scratch("agents")?;
    let per_tool = clients.max(2);
    worktrees_of(&dirs, per_tool * tools.len() + 1, &mut Vec::new(), &mut |trees| {
        let group = |tool: usize| tool * per_tool..(tool + 1) * per_tool;
        for ((name, _, compiler), trees) in projects.iter().zip(trees) {
            for (tool, label) in tools.iter().enumerate() {
                let binary = match (*label, base) {
                    ("sr", _) => sr,
                    ("base", Base::Sr(other)) => other.as_path(),
                    _ => continue,
                };
                for tree in &trees[group(tool)] {
                    step(
                        &format!("{name}: {} import", binary.display()),
                        &mut sr_command(binary, tree, (&work.join("import"), compiler), &["import"]),
                    )?;
                }
            }
        }
        let args = ["build", "--locked", "--workspace"];
        let mut costs: Vec<Vec<Cost>> = vec![Vec::new(); tools.len()];
        // Each control that failed the check of a warning in a trial ([`check_warnings`]).
        let mut faulty = vec![false; tools.len()];
        let mut single = Vec::new();
        for index in 0..runs {
            let mut trial = scratch(&format!("agents-{index}"))?;
            let clean = || {
                trees
                    .iter()
                    .flatten()
                    .try_for_each(|tree| remove_tree(&tree.join("target")))
            };
            // One client of subrosa, in the worktree of the first project, with a store of its own.
            clean()?;
            let (_, _, compiler) = &projects[0];
            single.push(timed(
                &sr_command(
                    sr,
                    &trees[0][group(tools.len() - 1).start],
                    (&trial.join("single"), compiler),
                    &args,
                ),
                BUILD,
            )?);
            let command = |label: &str, name: &str, tree: &Path, compiler: &[String]| match label {
                "sr" => sr_command(sr, tree, (&trial.join("store"), compiler), &args),
                "cargo (shared target)" => {
                    let mut command = cargo_command(&cargo, &toolchain, tree, &trial.join("home-shared"), &args);
                    command.env("CARGO_TARGET_DIR", trial.join(format!("target-{name}")));
                    command
                }
                "cargo (separate targets)" => {
                    cargo_command(&cargo, &toolchain, tree, &trial.join("home-separate"), &args)
                }
                _ => {
                    let paths = (cargo.as_path(), toolchain.as_str(), compiler);
                    let (mut command, _) = base.command(paths, (tree, &trial), (&args, &args));
                    command.env_remove("CARGO_TARGET_DIR");
                    command
                }
            };
            for offset in 0..tools.len() {
                let tool = (index + offset) % tools.len();
                clean()?;
                let mut commands = Vec::new();
                for ((name, _, compiler), trees) in projects.iter().zip(trees) {
                    for client in 0..clients {
                        let same = matches!(tools[tool], "sr" | "cargo (shared target)");
                        let client = if same { 0 } else { client };
                        commands.push(command(tools[tool], name, &trees[group(tool).start + client], compiler));
                    }
                }
                costs[tool].push(together(&commands, true)?);
                if tools[tool] != "sr" {
                    base.held(&trial)?;
                }
            }
            for ((name, _, compiler), trees) in projects.iter().zip(trees) {
                let verdicts = check_warnings(
                    name,
                    (tools, trees, per_tool),
                    (&cargo, &toolchain, &trial),
                    |tool, tree| command(tools[tool], name, tree, compiler),
                )?;
                for (tool, fault) in verdicts.into_iter().enumerate() {
                    match (tools[tool], fault) {
                        ("sr", Some(fault)) => return Err(fault),
                        (_, Some(fault)) => {
                            println!("summary: {fault}");
                            faulty[tool] = true;
                        }
                        (_, None) => {}
                    }
                }
            }
            trial.keep = false;
        }
        let ours = tools.len() - 1;
        let what = format!("{} cold, {clients} clients of each", names.join(" "));
        for (tool, name) in tools.iter().enumerate().take(ours) {
            let mut turns = Turns::of(name);
            for (theirs, sr) in costs[tool].iter().zip(&costs[ours]) {
                turns.push(*theirs, *sr);
            }
            // A control that showed the output of another worktree did other work than `sr`, so its times gate nothing.
            match faulty[tool] {
                true => summary.publish(&turns, format!("{what}, with the output of another worktree")),
                false => summary.gate(&turns, what.clone(), 1),
            }
        }
        let mut turns = Turns::of("sr (one client)");
        for (one, all) in single.iter().zip(&costs[ours]) {
            turns.push(*one, *all);
        }
        summary.publish(&turns, format!("{what}, against one client of subrosa"));
        Ok(())
    })?;
    work.keep = false;
    Ok(())
}

/// Builds Tokio's integration tests in distinct commits. Every completed worktree still owns its outputs.
fn disk(count: usize, sr: &Path) -> Result<(), String> {
    let project = bench::checkout("tokio")?;
    let toolchain = run::pinned_toolchain()?.channel;
    let cargo = run::installed_cargo(&toolchain)?;
    let compiler = sr_toolchain(&cargo, &bench::project_toolchain(&project)?);
    let (key, admission) = crate::scratch::admission().map_err(|error| error.to_string())?;
    let metadata = workspace_metadata(&project, &cargo, &toolchain)?;
    let expected: BTreeSet<_> = metadata
        .get("packages")
        .items()
        .iter()
        .flat_map(|pkg| {
            pkg.get("targets")
                .items()
                .iter()
                .filter(|t| t.get("kind").items().iter().any(|k| k.text() == "test"))
                .map(|t| (pkg.get("name").text(), t.get("name").text()))
        })
        .collect();
    if expected.is_empty() {
        return Err("Cargo names no Tokio integration tests".to_owned());
    }
    bench::trial_worktrees(&project, count, true, |trees| {
        let dir = trees[0].parent().ok_or("worktrees have no parent")?;
        let store = dir.join("store");
        let mut binaries = BTreeMap::new();
        let mut measured = BTreeSet::new();
        let mut previous = BTreeMap::new();
        let channel = |tree: &Path, args: &[&str]| {
            let mut command = sr_command(sr, tree, (&store, &compiler), args);
            command.args(["--set", "store-size=512MiB"]).env(key, &admission);
            command
        };
        for (index, tree) in trees.iter().enumerate() {
            let library = "tokio/src/lib.rs";
            let path = tree.join(library);
            let mut file = fs::OpenOptions::new().append(true).open(&path).map_err(named(&path))?;
            writeln!(
                file,
                "\n#[doc(hidden)]\npub const SUBROSA_LAB_REVISION: usize = {index};"
            )
            .map_err(named(&path))?;
            drop(file);
            bench::git(tree, &["commit", "-qm", "Change the Tokio library", "--", library])?;
            let commit = run::output(run::git(tree).args(["rev-parse", "HEAD"]))?;
            step("import Tokio", &mut channel(tree, &["import"]))?;
            // The worktree stays live from its build to the check of its executables, as for a developer who runs its
            // tests next. Then it idles, and a sweep can take its outputs (disk spec D7).
            let live = live(&store, tree)?;
            const FEATURES: &str = "tokio/full,tokio/test-util,tokio-stream/full,tokio-util/full,tests-integration/full,tests-integration/wasi-rt";
            let mut build = channel(
                tree,
                &[
                    "--format",
                    "json",
                    "build",
                    "--kind",
                    "test",
                    "--profile",
                    "test",
                    "--locked",
                    "--workspace",
                    "--features",
                    FEATURES,
                ],
            );
            let started = Instant::now();
            let sample = || {
                let (_, free) = subrosa::sys::fs::free(dir).map_err(named(&dir))?;
                println!(
                    "worktree {} {:.3}s free {free} bytes",
                    index + 1,
                    started.elapsed().as_secs_f64()
                );
                Ok::<_, String>(())
            };
            sample()?;
            let (cost, status, out, err) = thread::scope(|scope| {
                let (send, recv) = std::sync::mpsc::sync_channel(1);
                let build = spec(&build);
                scope.spawn(move || {
                    let result = completed(&ProcessSpec {
                        stdout: true,
                        deadline: Some(BUILD),
                        ..build
                    });
                    // An error reading the volume ends the receiver.
                    drop(send.send(result));
                });
                loop {
                    match recv.recv_timeout(Duration::from_secs(10)) {
                        Ok(result) => break result,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => sample()?,
                        Err(error) => break Err(error.to_string()),
                    }
                }
            })?;
            sample()?;
            println!(
                "worktree {} commit {commit} wall {:.3}s {status:?}",
                index + 1,
                cost.wall
            );
            write(dir.join(format!("build-{index}.jsonl")), &out)?;
            write(dir.join(format!("build-{index}.stderr")), &err)?;
            for line in out.lines().filter(|line| line.contains("SR5020")) {
                let row = Json::parse(line)?;
                if row.get("type").text() == "diagnostic" && row.get("code").text() == "SR5020" {
                    return Err(format!("worktree {}: {line}", index + 1));
                }
            }
            if status != Status::Exited(0) {
                return Err(format!(
                    "Tokio build failed: see {}",
                    dir.join(format!("build-{index}.jsonl")).display()
                ));
            }
            let (_, plan, _) = ran(build.arg("--plan"), BUILD, true)?;
            write(dir.join(format!("plan-{index}.jsonl")), &plan)?;
            let files = test_outputs(&plan, &out, &expected)?;
            let mut found = BTreeMap::new();
            let mut scan = || -> std::io::Result<()> {
                for dir in fs::read_dir(store.join("out"))? {
                    for entry in fs::read_dir(dir?.path())? {
                        let entry = entry?;
                        let leaf = entry.file_name();
                        let Some((name, ran)) = leaf.to_str().and_then(|name| files.get_key_value(name)) else {
                            continue;
                        };
                        let path = entry.path();
                        if *ran && measured.insert(path.clone()) {
                            let mut file = fs::File::open(&path)?;
                            binaries.insert(subrosa::digest::B3::read(&mut file)?, file.metadata()?.len());
                        } else if *ran || previous.get(name) != Some(&path) {
                            continue;
                        }
                        if found.insert(name.clone(), path).is_some() {
                            return Err(std::io::Error::other(format!(
                                "more than one new executable for {name}"
                            )));
                        }
                    }
                }
                Ok(())
            };
            scan().map_err(|error| error.to_string())?;
            if found.len() != files.len() {
                return Err(format!(
                    "missing test executables for {commit}: {:?}",
                    files
                        .keys()
                        .filter(|name| !found.contains_key(*name))
                        .collect::<Vec<_>>()
                ));
            }
            println!(
                "worktree {}: {} integration tests, {} distinct binary bytes across all commits",
                index + 1,
                found.len(),
                binaries.values().sum::<u64>()
            );
            previous = found;
            drop(live);
            // `sr store gc` waits for the sweep that a close started, so the scan follows it.
            ran(&channel(tree, &["store", "gc"]), BUILD, true)?;
            let (_, stats, _) = ran(&channel(tree, &["--format", "json", "store", "stats"]), BUILD, true)?;
            print!("{stats}");
            if index + 1 == count {
                let bytes = binaries.values().sum::<u64>();
                if bytes <= 512 << 20 {
                    return Err(format!(
                        "the {bytes} distinct test bytes do not exceed the 512 MiB store budget"
                    ));
                }
                let totals = stats.lines().map(Json::parse).collect::<Result<Vec<_>, _>>()?;
                let store = totals
                    .iter()
                    .find(|row| row.get("type").text() == "store")
                    .ok_or("missing store stats")?;
                let pinned = totals
                    .iter()
                    .filter(|row| row.get("type").text() == "class")
                    .map(|row| row.get("pinned").number())
                    .sum::<u64>();
                let (physical, budget) = (store.get("physical").number(), store.get("size").number());
                println!("idle live build bytes 0, pinned {pinned}, physical {physical}, budget {budget}");
                if physical > budget.saturating_add(budget / 20) {
                    return Err("disk promise 2 failed with all builds idle".to_owned());
                }
            }
        }
        Ok(())
    })
}

/// Takes the activity lock of the workspace at `tree` in `store`, shared, as a command that runs there holds it (disk
/// spec D7). Its `root` file names the real path of the root. A demotion holds the lock for a moment, so the take waits
/// for at most a minute.
fn live(store: &Path, tree: &Path) -> Result<fs::File, String> {
    let real = fs::canonicalize(tree).map_err(named(&tree))?;
    let states = store.join("state");
    let state = (fs::read_dir(&states).map_err(named(&states))?.flatten())
        .map(|dir| dir.path())
        // Both sides canonical: Windows gives `\\?\` to `real`, and `sr` writes the plain form.
        .find(|dir| {
            fs::read_to_string(dir.join("root")).is_ok_and(|root| fs::canonicalize(root).is_ok_and(|root| root == real))
        })
        .ok_or_else(|| format!("the store holds no state of {}", tree.display()))?;
    let path = state.join("active.lock");
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(named(&path))?;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match lock.try_lock_shared() {
            Ok(()) => return Ok(lock),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            Err(error) => return Err(format!("the activity lock of {}: {error}", tree.display())),
        }
    }
}

/// Reads the upstream workspace targets without resolving dependencies or changing the lock.
fn workspace_metadata(tree: &Path, cargo: &Path, toolchain: &str) -> Result<Json, String> {
    let mut command = Command::new(cargo);
    command.current_dir(tree).args([
        "metadata",
        "--no-deps",
        "--locked",
        "--offline",
        "--format-version",
        "1",
    ]);
    let (_, out, _) = ran(bench::plain_cargo(&mut command, toolchain), FETCH, true)?;
    Json::parse(&out)
}

/// Matches each upstream test to its executable and the recorded result of its action.
fn test_outputs(plan: &str, events: &str, expected: &BTreeSet<(&str, &str)>) -> Result<BTreeMap<String, bool>, String> {
    let mut completed = BTreeMap::new();
    for line in events.lines() {
        let row = Json::parse(line)?;
        if row.get("type").text() == "event" && row.get("event").text() == "end" {
            let ran = match row.get("reason").text() {
                "ran" => true,
                "reused" => false,
                other => return Err(format!("unexpected action result {other:?}")),
            };
            completed.insert(row.get("action").number(), ran);
        }
    }
    let rows = plan.lines().map(Json::parse).collect::<Result<Vec<_>, _>>()?;
    let units: BTreeMap<_, _> = rows
        .iter()
        .filter(|row| row.get("type").text() == "unit" && row.get("kind").text() == "test")
        .map(|row| {
            (
                row.get("index").number(),
                (row.get("package").text(), row.get("crate").text()),
            )
        })
        .collect();
    let mut names = BTreeMap::new();
    for row in rows.iter().filter(|row| row.get("type").text() == "action") {
        let Some(unit) = units
            .get(&row.get("unit").number())
            .filter(|unit| expected.contains(*unit))
        else {
            continue;
        };
        let args = row.get("args").items();
        let name = args
            .windows(2)
            .find(|pair| pair[0].text() == "--crate-name")
            .ok_or("test has no crate name")?[1]
            .text();
        let suffix = args
            .iter()
            .find_map(|arg| arg.text().strip_prefix("extra-filename="))
            .ok_or("test has no output suffix")?;
        let action = row.get("index").number();
        let ran = completed
            .get(&action)
            .ok_or_else(|| format!("test action {action} has no result"))?;
        // The executable of a test of the host, which ends in `.exe` on Windows.
        let exe = std::env::consts::EXE_SUFFIX;
        names.insert(*unit, (format!("{name}{suffix}{exe}"), *ran));
    }
    if !expected.iter().eq(names.keys()) {
        return Err(format!(
            "missing Cargo tests: {:?}",
            expected
                .iter()
                .filter(|unit| !names.contains_key(*unit))
                .collect::<Vec<_>>()
        ));
    }
    let files: BTreeMap<_, _> = names.into_values().collect();
    if files.len() != expected.len() {
        return Err("two Cargo tests have the same executable name".to_owned());
    }
    Ok(files)
}

/// Checks a real library warning against independent Cargo output before accepting the times of a trial. Each tool, by
/// its group of `count` worktrees of `trees`, builds each worktree at once after the warning goes into the second one.
/// Gives, for each tool, `None` when only that worktree showed the warning, else what each worktree showed. A tool can
/// fail this check by design: Cargo with one target directory for each worktree replays the output of another worktree
/// whose paths match. An error is a check that could not run, such as a Cargo control that missed the warning.
fn check_warnings(
    project: &str,
    (tools, trees, count): (&[&str], &[PathBuf], usize),
    (cargo, toolchain, trial): (&Path, &str, &Path),
    command: impl Fn(usize, &Path) -> Command,
) -> Result<Vec<Option<String>>, String> {
    let (control_tree, trees) = trees.split_last().ok_or("missing Cargo control worktree")?;
    let metadata = workspace_metadata(control_tree, cargo, toolchain)?;
    let source = metadata
        .get("packages")
        .items()
        .iter()
        .flat_map(|package| package.get("targets").items())
        .find(|target| {
            target
                .get("kind")
                .items()
                .iter()
                .any(|kind| matches!(kind.text(), "lib" | "rlib"))
        })
        .ok_or_else(|| format!("{project}: no workspace library for the warning"))?;
    let path = Path::new(source.get("src_path").text());
    let relative = path
        .strip_prefix(metadata.get("workspace_root").text())
        .map_err(|error| error.to_string())?;
    let control_path = control_tree.join(relative);
    let original = read(&control_path)?;
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let variable = format!(
        "subrosa_lab_unused_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let warning = format!("unused variable: `{variable}`");
    let changed = format!("{original}\n#[warn(unused_variables)]\nconst _: () = {{ let {variable} = (); }};\n");
    write(&control_path, &changed)?;
    let reports = |command: &Command| {
        ran(command, BUILD, true).map(|(_, out, err)| out.contains(&warning) || err.contains(&warning))
    };
    let mut control = Command::new(cargo);
    control
        .current_dir(control_tree)
        .args(["check", "--locked", "--workspace"]);
    bench::plain_cargo(&mut control, toolchain).env("CARGO_TARGET_DIR", trial.join("warning-control"));
    if !reports(&control)? {
        return Err(format!(
            "{project}: Cargo missed {warning} in {}",
            control_path.display()
        ));
    }
    let check = |tool: usize, group: &[PathBuf]| {
        let path = group[1].join(relative);
        if read(&path)? != original {
            return Err(format!("library differs from the Cargo control at {}", path.display()));
        }
        write(&path, &changed)?;
        let commands: Vec<_> = group.iter().map(|tree| command(tool, tree)).collect();
        let found = thread::scope(|scope| {
            let runs: Vec<_> = commands
                .iter()
                .map(|command| scope.spawn(|| reports(command)))
                .collect();
            runs.into_iter()
                .map(|run| run.join().map_err(|_| "a diagnostic client panicked")?)
                .collect::<Result<Vec<_>, String>>()
        })?;
        println!(
            "{project} {} warning in {}: Cargo control true, worktrees {found:?}",
            tools[tool],
            relative.display()
        );
        write(&path, &original)?;
        Ok(
            (!found.iter().copied().eq((0..group.len()).map(|index| index == 1))).then(|| {
                format!(
                    "{project} {}: the warning of worktree 2 of {} showed in the worktrees {found:?}",
                    tools[tool],
                    group.len()
                )
            }),
        )
    };
    let verdicts = (trees.chunks_exact(count).enumerate())
        .map(|(tool, group)| check(tool, group).map_err(|error| format!("{project} {}: {error}", tools[tool])))
        .collect::<Result<Vec<_>, String>>()?;
    write(&control_path, &original)?;
    Ok(verdicts)
}

/// Runs `body` with `count` fresh worktrees of each directory of `dirs` after those in `made`. A failed trial keeps its checkouts.
fn worktrees_of<Body: FnMut(&[Vec<PathBuf>]) -> Result<(), String>>(
    dirs: &[PathBuf],
    count: usize,
    made: &mut Vec<Vec<PathBuf>>,
    body: &mut Body,
) -> Result<(), String> {
    match dirs.split_first() {
        None => body(made),
        Some((dir, rest)) => bench::trial_worktrees(dir, count, true, |trees| {
            made.push(trees.to_vec());
            let result = worktrees_of(rest, count, made, body);
            made.pop();
            result
        }),
    }
}

/// One workload of concurrent clients. Every client has the same resource observation window.
fn together(commands: &[Command], collect: bool) -> Result<Cost, String> {
    let specs: Vec<_> = commands
        .iter()
        .map(|command| ProcessSpec {
            deadline: Some(BUILD),
            ..spec(command)
        })
        .collect();
    let (cost, results) = measured(&specs, collect)?;
    for (spec, ran) in specs.iter().zip(results) {
        if ran.status != Status::Exited(0) {
            let mut errors = Vec::new();
            ran.stderr
                .reader()
                .and_then(|mut reader| reader.read_to_end(&mut errors))
                .map_err(named(&spec.program))?;
            return Err(command_error(spec, ran.status, &String::from_utf8_lossy(&errors)));
        }
    }
    Ok(cost)
}

/// Runs `commands` at once as one workload ([`measured`]). Gives the cost, and the exit status and both streams of each
/// client.
fn clients(commands: &[Command]) -> Result<(Cost, Vec<(Status, String)>), String> {
    let specs: Vec<_> = (commands.iter())
        .map(|command| ProcessSpec {
            stdout: true,
            deadline: Some(BUILD),
            ..spec(command)
        })
        .collect();
    let (cost, results) = measured(&specs, true)?;
    let mut outputs = Vec::new();
    for (spec, ran) in specs.iter().zip(results) {
        let (mut text, mut errors) = (String::new(), Vec::new());
        (ran.stdout.reader())
            .and_then(|mut reader| reader.read_to_string(&mut text))
            .map_err(named(&spec.program))?;
        (ran.stderr.reader())
            .and_then(|mut reader| reader.read_to_end(&mut errors))
            .map_err(named(&spec.program))?;
        text.push_str(&String::from_utf8_lossy(&errors));
        outputs.push((ran.status, text));
    }
    Ok((cost, outputs))
}

/// The units that Cargo compiled, from its `Compiling` lines, that subrosa compiled, from its build records, and
/// that Mitts compiled, from its line `[mitts::stats] compiled=N ...`.
fn compiled(text: &str) -> u64 {
    let records: u64 = (text.lines())
        .filter_map(|line| Json::parse(line).ok())
        .filter(|record| record.get("type").text() == "build" && !record.get("compiled").is_null())
        .map(|record| record.get("compiled").number())
        .sum();
    let lines = text
        .lines()
        .filter(|line| line.trim_start().starts_with("Compiling "))
        .count();
    let mitts: u64 = (text.lines())
        .filter_map(|line| line.trim_start().strip_prefix("[mitts::stats] compiled="))
        .filter_map(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
        .sum();
    records + lines as u64 + mitts
}

/// Alternates the release binary with and without collection. Both arms use the same workspace and private outputs.
fn observer(name: &str, runs: usize, sr: &Path, summary: &mut Summary) -> Result<(), String> {
    let project = bench::checkout(name)?;
    let channel = bench::project_toolchain(&project)?;
    let cargo = cargo_binary(&channel)?;
    summary.version("cargo", &cargo)?;
    let compiler = sr_toolchain(&cargo, &channel);
    bench::with_trees(&project, 1, bench::Checkout::Worktree, |trees| {
        let tree = &trees[0];
        let mut work = scratch("observer")?;
        let build = |store: &Path| sr_command(sr, tree, (store, &compiler), &["build", "--locked", "--workspace"]);
        let shared = work.join("warm");
        step(
            "import the observer workspace",
            &mut sr_command(sr, tree, (&shared, &compiler), &["import"]),
        )?;
        let mut warm = Turns::of("collector off");
        let mut single = Turns::of("collector off");
        let mut cold = Turns::of("collector off");
        for turn in 0..runs {
            step("prepare the warm no-op", &mut build(&shared))?;
            let noop = |collect| together(&[build(&shared)], collect);
            warm.turn(turn, || noop(false), || noop(true))?;
            let clients = |count, collect| {
                remove_tree(&tree.join("target"))?;
                let mut private = scratch("observer-cold")?;
                let store = private.join("store");
                step(
                    "prepare the cold source cache",
                    &mut sr_command(sr, tree, (&store, &compiler), &["fetch", "--locked"]),
                )?;
                let commands: Vec<_> = (0..count).map(|_| build(&store)).collect();
                let cost = together(&commands, collect)?;
                private.keep = false;
                Ok(cost)
            };
            single.turn(turn, || clients(1, false), || clients(1, true))?;
            cold.turn(turn, || clients(5, false), || clients(5, true))?;
        }
        summary.publish(&warm, format!("{name} warm no-op, collector off / on"));
        summary.publish(&single, format!("{name} cold, one client, collector off / on"));
        summary.publish(&cold, format!("{name} cold, five clients, collector off / on"));
        work.keep = false;
        Ok(())
    })
}

/// Compares the registry versions in one Cargo workspace with all solutions in its native lock.
fn lock_difference(selected: &[(Sha256, String, Version)], path: &Path) -> Result<[BTreeSet<String>; 2], String> {
    let theirs: BTreeSet<String> = selected
        .iter()
        .map(|(_, name, version)| format!("{name} {version}"))
        .collect();
    let bytes = fs::read(path).map_err(named(path))?;
    let subrosa::format::lock::Read::One(lock) =
        subrosa::format::lock::read(&bytes).map_err(|error| format!("{}: {}", path.display(), error.message))?
    else {
        return Err(format!("{}: a lock with merge conflicts", path.display()));
    };
    // The identity of a record is `<name> <bucket>`, with ` (<source>)` for a source other than crates.io.
    let ours: BTreeSet<String> = lock
        .packages
        .iter()
        .chain(lock.solutions.iter().flat_map(|(_, packages)| packages))
        .filter(|package| !package.identity.contains(" ("))
        .filter_map(|package| Some(format!("{} {}", package.identity.split(' ').next()?, package.version)))
        .collect();
    Ok([&theirs - &ours, &ours - &theirs])
}

/// Runs `sr import` in the tree of each `sr` of a measure, once and outside the measure: `trees` holds the tree of the
/// base tool, then the tree of `sr`. Gives the path and the text of each manifest that an import wrote.
fn imports(
    name: &str,
    (sr, base): (&Path, &Base),
    trees: &[PathBuf],
    (store, compiler): (&Path, &[String]),
) -> Result<Vec<(PathBuf, String)>, String> {
    let mut binaries = vec![(sr, &trees[1])];
    if let Base::Sr(other) = base {
        binaries.push((other, &trees[0]));
    }
    let mut imported = Vec::new();
    for (binary, tree) in binaries {
        step(
            &format!("{name}: {} import", binary.display()),
            &mut sr_command(binary, tree, (store, compiler), &["import"]),
        )?;
        let manifest = tree.join("subrosa.toml");
        let text = read(&manifest)?;
        imported.push((manifest, text));
    }
    Ok(imported)
}

/// Removes the tree at `path`, which a view of subrosa can hold. A path with no entry is no error.
pub(crate) fn remove_tree(path: &Path) -> Result<(), String> {
    match subrosa::sys::fs::remove_protected(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {error}", path.display())),
        _ => Ok(()),
    }
}

/// The server of sccache of one trial of a clean rebuild. Its cache, its configuration, and its port are its own, so
/// no server or setting of the host serves the measure.
struct Sccache {
    sccache: PathBuf,
    trial: PathBuf,
    running: bool,
}

/// The port of the server of [`Sccache`]: not the default port 4226, where a server of the host can run.
const SCCACHE_PORT: &str = "4227";

/// The time limit for a statistics query or shutdown of sccache.
const SCCACHE: Duration = Duration::from_secs(60);

impl Sccache {
    /// Starts the server of sccache with its cache in `trial`.
    fn start(sccache: &Path, trial: &Path) -> Result<Self, String> {
        let config = trial.join("sccache.toml");
        write(&config, "")?;
        let mut server = Self {
            sccache: sccache.to_owned(),
            trial: trial.to_owned(),
            running: false,
        };
        // A timed Windows job kills the server when its launcher exits. The launcher bounds startup to ten seconds.
        step("start the trial sccache server", &mut server.command("--start-server"))?;
        server.running = true;
        Ok(server)
    }

    /// Sets `cargo` to compile through the server. A client that finds no server starts one with its own settings, so
    /// `cargo` takes the same settings as the server.
    fn wrap(&self, cargo: &mut Command) {
        self.own(cargo.env("RUSTC_WRAPPER", &self.sccache));
    }

    /// Gives `command` the settings of the server, and no setting of sccache from this process.
    fn own(&self, command: &mut Command) {
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("SCCACHE_") {
                command.env_remove(name);
            }
        }
        command
            .env("SCCACHE_CONF", self.trial.join("sccache.toml"))
            .env("SCCACHE_DIR", self.trial.join("sccache"))
            .env("SCCACHE_SERVER_PORT", SCCACHE_PORT);
    }

    /// The command of sccache with the argument `arg`, for the server.
    fn command(&self, arg: &str) -> Command {
        let mut command = Command::new(&self.sccache);
        self.own(command.arg(arg));
        command
    }

    /// The compile requests, the cache hits, and the cache misses of the server, which show that the cache served the
    /// measure.
    fn counts(&self) -> Result<String, String> {
        let (_, stats, _) = ran(&self.command("--show-stats"), SCCACHE, true)?;
        let counts: Vec<String> = (stats.lines())
            .filter_map(|line| line.trim().rsplit_once(char::is_whitespace))
            .map(|(label, count)| (label.trim(), count))
            .filter(|(label, _)| ["Compile requests", "Cache hits", "Cache misses"].contains(label))
            .map(|(label, count)| format!("{} {count}", label.to_lowercase()))
            .collect();
        Ok(counts.join(", "))
    }

    fn stop(mut self) -> Result<(), String> {
        self.running = false;
        timed(&self.command("--stop-server"), SCCACHE).map(drop)
    }
}

impl Drop for Sccache {
    /// Stops a server that a failed measure left.
    fn drop(&mut self) {
        if self.running {
            // The measure failed already, and its error is the one to report.
            drop(timed(&self.command("--stop-server"), SCCACHE));
        }
    }
}

/// The root manifest `imported` without the dependency tables of `dev` and `test` that `sr import` writes, so subrosa builds
/// dependencies with its native defaults.
fn native_dependencies(imported: &str) -> String {
    let mut skip = false;
    (imported.split_inclusive('\n'))
        .filter(|line| {
            if line.starts_with('[') {
                skip = ["[profile.dev.deps]\n", "[profile.test.deps]\n"].contains(line);
            }
            !skip
        })
        .collect()
}

/// What one handshake of subrosa gave.
struct Handshake {
    /// The connect, in seconds.
    connect: f64,
    /// The TLS handshake, in seconds.
    handshake: f64,
    /// The ClientHello messages of the client: one round trip each, and 2 after a HelloRetryRequest.
    hellos: usize,
    /// Whether the server chose HTTP/2.
    h2: bool,
}

/// The handshake matrix: for each origin, the handshakes and downloads of subrosa and of curl, in turns.
fn tls(runs: usize) -> Result<(), String> {
    let mut work = scratch("tls")?;
    let net_runtime = Runtime::new().map_err(|error| error.to_string())?;
    // The curl of PATH: on Windows the curl of the system, on Schannel, as the libcurl of Cargo is there.
    let version = run::output(Command::new("curl").arg("--version"))?;
    println!("{}", version.lines().next().unwrap_or_default());
    // The curl of Windows has no HTTP/2, so it gets HTTP/1.1, and the line names the version that each run took.
    let h2 = (version.lines())
        .any(|line| line.starts_with("Features:") && line.split_whitespace().any(|feature| feature == "HTTP2"));
    for url in ORIGINS {
        let host = url.trim_start_matches("https://").split('/').next().unwrap_or_default();
        let (mut ours, mut downloads, mut curls) = (Vec::new(), Vec::new(), Vec::new());
        for index in 0..runs {
            let mut sr = || -> Result<(), String> {
                ours.push(handshake(host)?);
                downloads.push(download(&net_runtime, url)?);
                Ok(())
            };
            let mut curl = || curl_times(url, &work, h2).map(|times| curls.push(times));
            if index.is_multiple_of(2) {
                curl()?;
                sr()?;
            } else {
                sr()?;
                curl()?;
            }
        }
        let hellos = ours.iter().map(|shake| shake.hellos).max().unwrap_or_default();
        let protocol = if ours.iter().all(|shake| shake.h2) {
            "h2"
        } else {
            "http/1.1"
        };
        let ms = |values: Vec<f64>| format!("{:.1} ms", median(values) * 1e3);
        println!(
            "{host}: subrosa connect {}, handshake {}, {hellos} round trip(s), {protocol}, download {} | curl connect {}, \
             handshake {}, download {}, HTTP {}",
            ms(ours.iter().map(|shake| shake.connect).collect()),
            ms(ours.iter().map(|shake| shake.handshake).collect()),
            ms(downloads),
            ms(curls.iter().map(|times| times.1 - times.0).collect()),
            ms(curls.iter().map(|times| times.2 - times.1).collect()),
            ms(curls.iter().map(|times| times.3).collect()),
            curls.first().map_or("", |times| times.4.as_str()),
        );
    }
    work.keep = false;
    Ok(())
}

/// A connect to port 443 of `host` and a TLS handshake through `tls::Session` with a new client, so no session
/// resumes. The lookup of the name does not count.
fn handshake(host: &str) -> Result<Handshake, String> {
    let failed = |error: &dyn std::fmt::Display| format!("{host}: {error}");
    let client = tls::Client::new(Trust::Host).map_err(|error| failed(&error))?;
    let address = ((host, 443).to_socket_addrs().map_err(|error| failed(&error))?)
        .next()
        .ok_or_else(|| failed(&"no address"))?;
    let started = Instant::now();
    let mut stream = TcpStream::connect(address).map_err(|error| failed(&error))?;
    let connect = started.elapsed().as_secs_f64();
    let started = Instant::now();
    let mut session = client.session(host).map_err(|error| failed(&error))?;
    let (mut out, mut hellos) = (Vec::new(), 0);
    loop {
        session.transmit(&mut out);
        if !out.is_empty() {
            hellos += client_hellos(&out);
            stream.write_all(&out).map_err(|error| failed(&error))?;
            out.clear();
        }
        if !session.handshaking() {
            break;
        }
        let mut buffer = session.buffer();
        let start = buffer.len();
        buffer.resize(buffer.capacity(), 0);
        let count = stream.read(&mut buffer[start..]).map_err(|error| failed(&error))?;
        buffer.truncate(start + count);
        session.received(buffer, &mut |_| {}).map_err(|error| failed(&error))?;
        if count == 0 {
            return Err(failed(&"the server closed the connection in the handshake"));
        }
    }
    Ok(Handshake {
        connect,
        handshake: started.elapsed().as_secs_f64(),
        hellos,
        h2: session.h2(),
    })
}

/// The ClientHello messages in `records`, whole TLS records of the client: a handshake record (type 22) whose first
/// message is a ClientHello (type 1). A HelloRetryRequest makes the client send a second one. The other records of a
/// handshake, such as the ChangeCipherSpec of middlebox compatibility, wait for no answer.
fn client_hellos(mut records: &[u8]) -> usize {
    let mut hellos = 0;
    while let [kind, _, _, high, low, rest @ ..] = records {
        let length = usize::from(*high) << 8 | usize::from(*low);
        hellos += usize::from(*kind == 22 && rest.first() == Some(&1));
        records = rest.get(length..).unwrap_or_default();
    }
    hellos
}

/// Times a fresh subrosa client's GET of `url` through body completion. Includes DNS lookup, connection, and handshake.
fn download(runtime: &Runtime, url: &str) -> Result<f64, String> {
    let net = Net::new(Config::default());
    let started = Instant::now();
    runtime.run(async |_| crate::compat::get(&net, url, |_| Ok(())).await)?;
    Ok(started.elapsed().as_secs_f64())
}

/// curl GET timings for `url` in seconds, with HTTP/2 when `h2` holds. Gives lookup, connection, handshake
/// completion, body completion, and HTTP version.
fn curl_times(url: &str, work: &Path, h2: bool) -> Result<(f64, f64, f64, f64, String), String> {
    let output = Command::new("curl")
        .args(["--silent", "--show-error"])
        .args(h2.then_some("--http2"))
        .arg("--output")
        .arg(work.join("curl.out"))
        .args([
            "--write-out",
            "%{time_namelookup} %{time_connect} %{time_appconnect} %{time_total} %{http_version}",
            url,
        ])
        .output()
        .map_err(|error| format!("curl: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("curl {url}: {}: {}", output.status, stderr.trim()));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let fields: Vec<&str> = text.split_whitespace().collect();
    let second = |at: usize| {
        fields
            .get(at)
            .and_then(|field| field.parse().ok())
            .ok_or_else(|| format!("curl {url}: {text}"))
    };
    Ok((
        second(0)?,
        second(1)?,
        second(2)?,
        second(3)?,
        fields.get(4).unwrap_or(&"").to_string(),
    ))
}

/// One-line extraction comparison for crates.io archives in corpus project `name`'s lock. tar processes archives
/// sequentially. subrosa uses each thread count.
fn unpack(name: &str) -> Result<(), String> {
    let dir = bench::checkout(name)?;
    // The Cargo home stays, so a later run reads the archives that the first one downloaded.
    let home = bench::bench_dir().join("lab-cargo-home");
    let toolchain = run::pinned_toolchain()?.channel;
    let fetch = cargo_command(
        &cargo_binary(&toolchain)?,
        &toolchain,
        &dir,
        &home,
        &["fetch", "--locked"],
    );
    timed(&fetch, FETCH)?;
    let caches = home.join("registry/cache");
    let cache = (fs::read_dir(&caches).map_err(named(&caches))?)
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("index.crates.io-"))
        })
        .ok_or("the Cargo home has no cache of crates.io")?;
    let archives: Vec<(PathBuf, Sha256, String, Version)> = (archives(&dir)?.into_iter())
        .map(|(checksum, name, version)| (cache.join(format!("{name}-{version}.crate")), checksum, name, version))
        .collect();
    unpack_archives(name, &archives)
}

/// Measures the same archives with the host tar and each subrosa thread count.
fn unpack_archives(name: &str, archives: &[(PathBuf, Sha256, String, Version)]) -> Result<(), String> {
    let runtime = subrosa::sys::rt::Runtime::new().map_err(|error| error.to_string())?;
    runtime.run(async |context| {
        let mut work = scratch(&format!("unpack-{name}"))?;
        let out = work.join("tar");
        fs::create_dir_all(&out).map_err(named(&out))?;
        let started = Instant::now();
        for (path, ..) in archives {
            let status = (Command::new("tar").arg("-xzf").arg(path).arg("-C").arg(&out).status())
                .map_err(|error| format!("tar: {error}"))?;
            if !status.success() {
                return Err(format!("tar -xzf {}: {status}", path.display()));
            }
        }
        let mut line = format!(
            "{name}: {} archives, {} files | tar {:.2} s | subrosa",
            archives.len(),
            count(&out),
            started.elapsed().as_secs_f64()
        );
        for threads in THREADS {
            let store = work.join(format!("store-{threads}"));
            let next = AtomicUsize::new(0);
            let started = Instant::now();
            let unpacked: Vec<_> = thread::scope(|scope| {
                let workers: Vec<_> = (0..threads)
                    .map(|_| {
                        scope.spawn(|| {
                            let mut unpacked = Vec::new();
                            while let Some(archive) = archives.get(next.fetch_add(1, Ordering::Relaxed)) {
                                let expected = out.join(format!("{}-{}", archive.2, archive.3));
                                unpacked.push(unpack_one(context, &store, archive).map(|actual| (expected, actual)));
                            }
                            unpacked
                        })
                    })
                    .collect();
                workers
                    .into_iter()
                    .flat_map(|worker| {
                        worker
                            .join()
                            .unwrap_or_else(|_| vec![Err("an unpack worker panicked".to_owned())])
                    })
                    .collect()
            });
            let elapsed = started.elapsed().as_secs_f64();
            for result in unpacked {
                let (expected, actual) = result?;
                check_tree(&expected, &actual).map_err(named(&actual))?;
            }
            write!(line, " {threads}: {elapsed:.2} s").unwrap_or_default();
        }
        println!("{line}");
        work.keep = false;
        Ok(())
    })
}

/// Unpacks one archive into `store`, in the chunks of 64 KiB that a response gives.
fn unpack_one(
    context: &subrosa::sys::rt::Context,
    store: &Path,
    (path, checksum, name, version): &(PathBuf, Sha256, String, Version),
) -> Result<PathBuf, String> {
    let failed = |error: &dyn std::fmt::Display| format!("{name} {version}: {error}");
    let bytes = fs::read(path).map_err(|error| failed(&error))?;
    let mut unpack = Unpack::new(
        context,
        store,
        ("crates-io", name, version),
        *checksum,
        Some(bytes.len() as u64),
    )
    .map_err(|error| failed(&error))?;
    for chunk in bytes.chunks(64 << 10) {
        unpack.feed(chunk).map_err(|error| failed(&error))?;
    }
    unpack.finish().map_err(|error| failed(&error))
}

/// Checks file names, contents, and link targets against the host tar after timing ends.
fn check_tree(expected: &Path, actual: &Path) -> std::io::Result<()> {
    let names = |dir| -> std::io::Result<BTreeSet<OsString>> {
        fs::read_dir(dir)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect()
    };
    let expected_names = names(expected)?;
    if expected_names != names(actual)? {
        return Err(std::io::Error::other("the entry names differ from tar"));
    }
    for name in expected_names {
        let (expected, actual) = (expected.join(&name), actual.join(name));
        let kind = fs::symlink_metadata(&expected)?.file_type();
        if kind != fs::symlink_metadata(&actual)?.file_type() {
            return Err(std::io::Error::other("the entry kind differs from tar"));
        }
        if kind.is_dir() {
            check_tree(&expected, &actual)?;
        } else if kind.is_symlink() {
            if fs::read_link(&expected)? != fs::read_link(&actual)? {
                return Err(std::io::Error::other("the link target differs from tar"));
            }
        } else if fs::read(&expected)? != fs::read(&actual)? {
            return Err(std::io::Error::other("the file contents differ from tar"));
        }
    }
    Ok(())
}

fn count(dir: &Path) -> usize {
    (fs::read_dir(dir).into_iter().flatten().flatten())
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => count(&entry.path()),
            Ok(_) => 1,
            Err(_) => 0,
        })
        .sum()
}

/// The checksum, the name, and the version of each crates.io archive of the lock of `dir`.
fn archives(dir: &Path) -> Result<Vec<(Sha256, String, Version)>, String> {
    let lock = dir.join("Cargo.lock");
    let bytes = std::fs::read(&lock).map_err(named(&lock))?;
    let locked = cargo::read(&bytes).map_err(|error| error.message)?;
    Ok((locked.into_iter())
        .filter(|package| package.source.as_deref() == Some(CRATES_IO))
        .filter_map(|package| Some((package.checksum?, package.name, package.version)))
        .collect())
}

/// Publishes the disposable fixture through OIDC, then checks its binary through the pinned Cargo.
fn staging(sr: &Path) -> Result<(), String> {
    if std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true") {
        return Err("the trusted-publishing probe requires GitHub Actions".to_owned());
    }
    if std::env::vars_os().any(|(name, _)| {
        let name = name.to_string_lossy().to_ascii_uppercase();
        name == "CARGO_REGISTRY_TOKEN" || (name.starts_with("CARGO_REGISTRIES_") && name.ends_with("_TOKEN"))
    }) {
        return Err("the trusted-publishing probe requires no registry token variable".to_owned());
    }
    let mut work = scratch("staging")?;
    fixtures::staging(&work)?;
    let toolchain = run::pinned_toolchain()?.channel;
    let cargo = cargo_binary(&toolchain)?;
    let compiler = sr_toolchain(&cargo, &toolchain);
    let record = work.join("publish.jsonl");
    let mut publish = sr_command(
        sr,
        &work,
        (&work.join("store"), &compiler),
        &["publish", "--registry", "staging", "--format", "json"],
    );
    publish.stdout(fs::File::create(&record).map_err(named(&record))?);
    step("staging: native trusted publish", &mut publish)?;
    let records = fs::read(&record).map_err(named(&record))?;
    staging_publishes(&records)?;
    print!("{}", String::from_utf8_lossy(&records));
    let home = work.join("cargo-home");
    write(
        home.join("config.toml"),
        "[registries.staging]\nindex = \"sparse+https://index.staging.crates.io/\"\n",
    )?;
    let install = work.join("install");
    let mut command = cargo_command(
        &cargo,
        &toolchain,
        &work,
        &home,
        &[
            "install",
            "--locked",
            "--registry",
            "staging",
            "--version",
            "=0.1.1",
            "sr-k7q2",
        ],
    );
    command.arg("--root").arg(&install);
    step("staging: Cargo consumes the published archive", &mut command)?;
    let ran = Command::new(
        install
            .join("bin")
            .join(format!("sr-k7q2{}", std::env::consts::EXE_SUFFIX)),
    )
    .output()
    .map_err(|error| error.to_string())?;
    if ran.status.code() != Some(0) || ran.stdout != b"ok\n" || !ran.stderr.is_empty() {
        return Err(format!(
            "the published binary gives {ran:?}, expected status 0, `ok` and one newline"
        ));
    }
    fs::copy(&record, root().join("target/staging-publish.jsonl")).map_err(named(&record))?;
    work.keep = false;
    Ok(())
}

/// Requires two new publishes. A present version cannot qualify an OIDC exchange.
fn staging_publishes(records: &[u8]) -> Result<(), String> {
    let text = std::str::from_utf8(records).map_err(|error| error.to_string())?;
    let mut seen = BTreeSet::new();
    for line in text.lines() {
        let mut fields = BTreeMap::new();
        let mut key = String::new();
        let mut reader = Reader::new(line.as_bytes()).map_err(|error| error.to_string())?;
        while let Some(event) = reader.next_event().map_err(|error| error.to_string())? {
            match event {
                Event::Key(name) => key = name.decode().into_owned(),
                Event::Str(value) => {
                    fields.insert(std::mem::take(&mut key), value.decode().into_owned());
                }
                _ => {}
            }
        }
        if fields.get("code").is_some_and(|code| code == "SR7015") {
            return Err("the registry did not revoke the trusted-publishing token".to_owned());
        }
        if fields.get("type").is_some_and(|kind| kind == "publish") {
            seen.insert(["name", "version", "registry", "outcome"].map(|key| fields.remove(key).unwrap_or_default()));
        }
    }
    let expected = ["sr-k7q2", "sr-k7q2-core"].map(|name| [name, "0.1.1", "staging", "published"].map(str::to_owned));
    if seen != BTreeSet::from(expected) {
        return Err(format!("expected two new staging publishes, found {seen:?}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{fs, io::Write};

    /// Contract (M7, `Writes`): the device counter of a trial counts each byte that a process flushes to the device of
    /// the trial, on each host. Catches a host with no counter, and a counter that misses a flushed write. Oracle: a
    /// control by hand. The test writes 16 MiB to a file of the trial and flushes it, so the device takes at least
    /// 16 MiB. The counter holds the whole device, so each other write of the host adds to it, and no upper bound holds.
    #[test]
    fn the_device_counter_counts_a_flushed_write() {
        let control = vec![0x5a; 16 << 20];
        let trial = crate::scratch::Scratch::new("device-writes").unwrap();
        let writes = super::Writes::start(&trial).expect("the device of the trial has a write counter");
        let mut file = fs::File::create(trial.join("control")).unwrap();
        file.write_all(&control).unwrap();
        file.sync_all().unwrap();
        let written = writes.bytes().unwrap();
        assert!(written >= control.len() as u64, "the device took {written} bytes");
    }

    /// A completed benchmark removes read-only cache directories. Its cleanup preserves files linked from outside the trial.
    /// The linked fixture keeps its original bytes and mode 0444. Changing shared permissions during cleanup
    /// would alter that mode.
    #[cfg(unix)]
    #[test]
    fn a_finished_trial_removes_a_read_only_cache_and_preserves_its_linked_source() {
        use std::{io::ErrorKind, os::unix::fs::PermissionsExt};

        let holder = crate::scratch::Scratch::new("cache-source").unwrap();
        let source = holder.join("source");
        fs::write(&source, b"original").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o444)).unwrap();

        let mut trial = super::scratch("read-only-cache").unwrap();
        let root = trial.to_path_buf();
        let cache = root.join("cache");
        fs::create_dir(&cache).unwrap();
        fs::hard_link(&source, cache.join("output")).unwrap();
        std::os::unix::fs::symlink(&*holder, cache.join("outside")).unwrap();
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o555)).unwrap();
        trial.keep = false;
        drop(trial);

        assert_eq!(fs::symlink_metadata(&root).unwrap_err().kind(), ErrorKind::NotFound);
        assert_eq!(fs::read(&source).unwrap(), b"original");
        assert_eq!(fs::metadata(source).unwrap().permissions().mode() & 0o777, 0o444);
    }
}
