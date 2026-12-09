//! The oracle of the reader of index lines and of the resolver: the pinned Cargo, in process.
//!
//! Usage, from this directory:
//! Run `cargo test --release --locked` to check campaign input rejection in the release profile.
//!
//! - `cargo run --release --locked -- fixtures <lines> <output>` writes one output line per input line.
//!   Each gives the `cargo-util-schemas` `IndexPackage` result, as in `tests/fixtures/index/`, or `{"error":true}` for rejected input.
//!   Features merge as Cargo merges `features2` into `features`.
//!   `rust_version` writes its three numbers, a number that it omits as 0, and `pubtime` its seconds since the Unix
//!   epoch.
//! - `cargo run --release --locked -- campaign <index checkout> <output> [--threads N] [--filter TEXT] [--roots FILE]
//!   [--skip-cargo TEXT]… [--bound SECONDS] [--minutes N]`: campaign 6.5 (`campaign.rs`).
//!   The bound of one resolve is 10 s by default. With `--minutes`, the run ends after that time and reports resolved roots.
//! - `cargo run --release --locked -- sets <index checkout> <roots> <output>` reads `name version` root lines.
//!   Writes subrosa versions, Cargo lock versions, and Cargo build versions for comparison with `cargo tree`.
//! - `cargo run --release --locked -- pubgrub <campaign output> <csv>`: the PubGrub comparison on the roots
//!   and the index commit of a campaign. The CSV is the output of `pubgrub-crates-benchmark` at the commit that the
//!   summary of the campaign names: in a directory whose `index` is a clone of the crates.io index, run
//!   `benchmark_from_crates --commit <commit> --with-solana --mode pub --threads <the threads of the campaign>`.

use std::{
    env,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use cargo_util_schemas::index::IndexPackage;
use serde_json::{Value, json};

mod campaign;
mod graph;
mod record;

use record::record;

fn main() -> ExitCode {
    execute().unwrap_or_else(|error| {
        eprintln!("resolve-compare: {error}");
        ExitCode::FAILURE
    })
}

fn execute() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let options = |index: &std::ffi::OsStr, output: &std::ffi::OsStr| campaign::Options {
        index: PathBuf::from(index),
        output: PathBuf::from(output),
        threads: 1,
        filter: None,
        roots: None,
        skip_cargo: Vec::new(),
        bound: Duration::ZERO,
        minutes: None,
    };
    match args.first().and_then(|arg| arg.to_str()) {
        Some("fixtures") if args.len() == 3 => {
            let text = fs::read_to_string(&args[1])?;
            let mut output = String::new();
            for line in text.lines() {
                writeln!(output, "{}", view(line))?;
            }
            if output.is_empty() {
                output.push('\n');
            }
            fs::write(&args[2], output)?;
        }
        Some("campaign") if args.len() >= 3 => {
            let mut options = options(&args[1], &args[2]);
            options.threads = std::thread::available_parallelism().map_or(1, usize::from);
            options.bound = Duration::from_secs(10);
            let mut rest = args.into_iter().skip(3);
            while let Some(flag) = rest.next() {
                let flag = flag.to_str().ok_or("a flag must be Unicode")?;
                let value = rest.next().ok_or_else(|| format!("missing value for {flag}"))?;
                if flag == "--roots" {
                    options.roots = Some(PathBuf::from(value));
                    continue;
                }
                let value = value
                    .into_string()
                    .map_err(|_| format!("{flag} requires a Unicode value"))?;
                match flag {
                    "--threads" => options.threads = value.parse()?,
                    "--filter" => options.filter = Some(value),
                    "--skip-cargo" => options.skip_cargo.push(value),
                    "--bound" => options.bound = Duration::from_secs(value.parse()?),
                    "--minutes" => options.minutes = Some(value.parse()?),
                    _ => return Err(format!("unknown flag {flag}").into()),
                }
            }
            campaign::run(&options)?;
        }
        Some("sets") if args.len() == 4 => campaign::sets(&options(&args[1], &args[3]), Path::new(&args[2])),
        Some("pubgrub") if args.len() == 3 => campaign::pubgrub(Path::new(&args[1]), Path::new(&args[2])),
        _ => {
            eprintln!(
                "usage: resolve-compare fixtures <lines> <output> | campaign <index> <output> [flags] | sets <index> \
                 <roots> <output> | pubgrub <campaign output> <csv>"
            );
            return Ok(ExitCode::from(2));
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// What Cargo reads of one index line.
pub fn view(line: &str) -> Value {
    let Ok(package) = serde_json::from_str::<IndexPackage<'_>>(line) else {
        return json!({ "error": true });
    };
    let mut features = package.features;
    for (name, entries) in package.features2.unwrap_or_default() {
        features.entry(name).or_default().extend(entries);
    }
    let deps: Vec<Value> = (package.deps.iter())
        .map(|dep| {
            json!({
                "name": dep.name,
                "req": dep.req,
                "features": dep.features,
                "optional": dep.optional,
                "default_features": dep.default_features,
                "target": dep.target,
                "kind": dep.kind,
                "registry": dep.registry,
                "package": dep.package,
                "artifact": dep.artifact,
                "bindep_target": dep.bindep_target,
                "lib": dep.lib,
            })
        })
        .collect();
    let rust_version = package.rust_version.map(|version| {
        let partial = version.to_partial();
        format!(
            "{}.{}.{}",
            partial.major,
            partial.minor.unwrap_or(0),
            partial.patch.unwrap_or(0)
        )
    });
    json!({
        "name": package.name,
        "vers": package.vers.to_string(),
        "deps": deps,
        "features": features.into_iter().collect::<Vec<_>>(),
        "cksum": package.cksum,
        "yanked": package.yanked.unwrap_or(false),
        "links": package.links,
        "rust_version": rust_version,
        "pubtime": package.pubtime.map(|time| time.as_second()),
        "v": package.v.unwrap_or(1),
    })
}
