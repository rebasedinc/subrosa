//! Development tasks for subrosa. Run as `cargo xtask <command>`.
//!
//! No third-party dependencies: it must build and run identically on every
//! lane, including Windows, with nothing installed beyond the pinned
//! toolchain. It uses subrosa's own formats (TOML edits, JSON records).

use std::{env, process::ExitCode};

mod bench;
mod compat;
mod dist;
mod fixtures;
mod fuzz;
mod gate;
mod lab;
#[path = "../../tests/support/macho.rs"]
mod macho;
mod manifest;
mod mutants;
mod oracle;
mod run;
#[path = "../../tests/support/scratch.rs"]
mod scratch;
mod selfhost;
mod soak;
mod test_only;
mod toolchain;
mod unicode;
mod update;

const USAGE: &str = "\
Usage: cargo xtask <command>

Commands
  fix [Cargo args]    Format each workspace, then lint and fix the selected packages
  test [Nextest args] Run tests in the selected packages
  explore             Explore admission event ordering with Loom
  gate [--check]
                      The full gate: each fix, then each check. CI passes --check, which writes nothing
  tools               Install or repair the pinned tools (cargo-nextest, cargo-deny, rustc 1.78.0)
  tools mutation      Install or repair cargo-nextest and cargo-mutants for the mutation audit
  tools-check         Verify the pinned toolchain, components, and tools, installing nothing
  sha256 FILE...      Print each file's SHA-256 digest through rscrypto
  update [--check | --workspace]
                      Update every lockfile. --workspace keeps compatible locked dependencies after manifest edits.
  dist build          Build the signed release inputs for this host
  dist check OLD_DIR NEW_DIR
                      Install, update, check, roll back, and remove two signed builds
  dist publish TAG    Publish the draft release of TAG when each receipt authenticates its archive
  self-host [--store <dir>]
                      subrosa formats, checks, builds, and tests this repository, then Cargo does, each step timed
  fuzz <target>...    Fuzz with libFuzzer and ASan (--all, --seconds N | --runs N|push --seed S)
  fixtures ...        Generate workspaces or platform-condition fixtures (generate|cfg)
  oracle --project DIR...   Compare the builds and test outcomes of subrosa with those of Cargo on vendored projects
                            (--features LIST after a project enables them in it; --corpus takes the oracle corpus,
                            and --project NAME one project of it; --plan-only compares the plans and builds nothing,
                            and --large takes the large projects)
  mutants leaves            Check the leaf count and hash with their behavioral test
  mutants --since REV       Mutation audit since REV (--jobs N, repeat --file GLOB to select files, --filter REGEX, --shard I/N, --list)
  compat list [--count N]   Write the N crates of crates.io with the most downloads (1000) to benches/compat/crates.txt
  compat run [--count N] [--jobs J] [--seconds S] [--work DIR] [NAME...]
                            The compatibility gate: compare the build and the tests of each crate of the list under subrosa
                            with those under Cargo, and give the share that builds as under Cargo
  bench ...           Cargo baselines, engine and runtime costs, micro-benchmarks, or the tables of the lab records
                      (cargo|engine|rt|micro|host|gzip|report)
  lab quick --list|WORKFLOW
                      List the quick workflows or measure one pair for a named workflow
  lab VERB [--runs N] [--against TOOL] [--own-defaults] [--clients N] [NAME...]
                      The daily workflows, a base tool and subrosa in turns: fetch, lock, build, check, edit,
                      test, bench, doc, coverage, worktree, worktree-edit, since, agents, tls (the handshake matrix),
                      unpack, staging (the OIDC publish probe), fresh-tests (five worktrees against a baseline sr),
                      observer (the collector cost), or capture FILE DIR -- PROGRAM [ARG...]
  soak --seed N --hours H [--until STEP] [--sr PATH] [--project NAME]
                      The weighted soak of parallel agent work: sr in worktrees of one corpus project, with
                      sampled results checked against clean runs. --until replays a seed up to that step
  unicode <ucd-dir>   Regenerate the terminal width table from Unicode data
";

fn main() -> ExitCode {
    // The Mac linker entry below makes this binary the program of subrosa (`sys::process::enter`). The library then
    // starts each child through that program as its start helper, and the machine service and each custody service
    // as its admission roles. So this binary serves those roles first, as `sr` does.
    #[cfg(unix)]
    if let Some(exit) = subrosa::sys::process::helper() {
        return exit;
    }
    if let Some(exit) = subrosa::sys::rt::admission_role(&env::args_os().skip(1).collect::<Vec<_>>()) {
        return exit;
    }
    #[cfg(target_os = "macos")]
    if let Some(program) = env::args_os().next()
        && let Some(exit) = subrosa::exec::mac_link(
            std::path::Path::new(&program),
            &env::args_os().skip(1).collect::<Vec<_>>(),
        )
    {
        return exit;
    }
    // The ecosystem oracle runs this binary as the rustc wrapper of Cargo, and a copy named `rustc` as the rustc of subrosa.
    if let Some(dir) = env::var_os(oracle::RECORD) {
        return oracle::record_run(std::path::Path::new(&dir));
    }
    // The scenario `concurrent-5` of the bench runs this binary as the parent of its checks.
    if let Ok(toolchain) = env::var(bench::TOGETHER) {
        return match bench::together(&toolchain, &env::args().skip(1).collect::<Vec<_>>()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                eprintln!("error: {message}");
                ExitCode::FAILURE
            }
        };
    }
    if let Ok(exe) = env::current_exe()
        && exe.file_stem().is_some_and(|stem| stem == "rustc")
    {
        return oracle::shim(&exe);
    }
    let args: Vec<String> = env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("bench") => bench::run(&args[1..]),
        Some("compat") => compat::run(&args[1..]),
        Some("dist") => dist::run(&args[1..]),
        Some("gate") => gate::run(&args[1..]),
        Some("fix") => gate::lint(true, &args[1..].iter().map(String::as_str).collect::<Vec<_>>()),
        Some("test") => gate::test(&args[1..].iter().map(String::as_str).collect::<Vec<_>>()),
        Some("explore") if args.len() == 1 => gate::explore(),
        Some("tools") => toolchain::install(&args[1..]),
        Some("tools-check") => toolchain::run(&args[1..]),
        Some("sha256") => sha256(&args[1..]),
        Some("update") => update::run(&args[1..]),
        Some("self-host") => selfhost::run(&args[1..]),
        Some("fixtures") => fixtures::run(&args[1..]),
        Some("fuzz") => fuzz::run(&args[1..]),
        Some("lab") => lab::run(&args[1..]),
        Some("mutants") => mutants::run(&args[1..]),
        Some("oracle") => oracle::run(&args[1..]),
        Some("soak") => soak::run(&args[1..]),
        Some("unicode") => unicode::run(&args[1..]),
        Some("-h" | "--help") | None => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some(other) => Err(format!("unknown command `{other}`\n\n{USAGE}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn sha256(paths: &[String]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("sha256 requires at least one file path".to_owned());
    }
    for path in paths {
        let mut hash = subrosa::digest::Sha256Stream::default();
        std::fs::File::open(path)
            .and_then(|mut file| {
                subrosa::digest::absorb(&mut file, |bytes| {
                    hash.update(bytes);
                    Ok(())
                })
            })
            .map_err(|error| format!("{path}: {error}"))?;
        println!("{}  {path}", hash.digest());
    }
    Ok(())
}
