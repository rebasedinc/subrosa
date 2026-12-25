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
//! - `cargo run --release --locked -- campaign <index checkout> <output> [--threads N] [--roots FILE] [--graphs]
//!   [--bound SECONDS]` compares the graphs of subrosa, Cargo and Buck2 (`campaign.rs`).
//!   Without a file of `name version` lines, it takes the last version of each crate. `--graphs` keeps the complete
//!   graphs. The bound of one resolve is 10 s by default.

use std::{env, fmt::Write as _, fs, path::PathBuf, process::ExitCode, time::Duration};

use cargo_util_schemas::index::IndexPackage;
use serde_json::{Value, json};

mod campaign;
mod graph;
mod record;
mod reindeer;

use record::record;

fn main() -> ExitCode {
    execute().unwrap_or_else(|error| {
        eprintln!("resolve-compare: {error}");
        ExitCode::FAILURE
    })
}

fn execute() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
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
            let mut options = campaign::Options {
                index: PathBuf::from(&args[1]),
                output: PathBuf::from(&args[2]),
                threads: std::thread::available_parallelism().map_or(1, usize::from),
                roots: None,
                graphs: false,
                bound: Duration::from_secs(10),
            };
            let mut rest = args.into_iter().skip(3);
            while let Some(flag) = rest.next() {
                let flag = flag.to_str().ok_or("a flag must be Unicode")?;
                if flag == "--graphs" {
                    options.graphs = true;
                    continue;
                }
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
                    "--bound" => options.bound = Duration::from_secs(value.parse()?),
                    _ => return Err(format!("unknown flag {flag}").into()),
                }
            }
            campaign::run(&options)?;
        }
        _ => {
            eprintln!(
                "usage: resolve-compare fixtures <lines> <output> | campaign <index> <output> [--threads N] [--roots FILE] \
                 [--graphs] [--bound SECONDS]"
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
