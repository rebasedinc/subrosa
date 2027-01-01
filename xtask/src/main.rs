//! Development tasks for subrosa. Run as `cargo xtask <command>`.
//!
//! No third-party dependencies: it must build and run identically on every
//! lane, including Windows, with nothing installed beyond the pinned
//! toolchain. It uses subrosa's own formats (TOML edits, JSON records).

use std::{env, ffi::OsString, path::Path, process::ExitCode};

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
mod release;
mod run;
#[path = "../../tests/support/scratch.rs"]
mod scratch;
mod soak;
mod test_only;
mod toolchain;
mod unicode;
mod update;

const USAGE: &str = "\
Usage: cargo xtask <command>

Commands
  fix [Cargo args]    Format each source file with `sr fmt`. Lint and fix the selected packages
  test [Nextest args] Run tests in the selected packages
  gate [--check] [lint | replay | unit | integration]
                      The full gate, or one part of it: each fix, then each check. --check writes no source file
  tools               Install or repair the pinned tools (cargo-nextest, cargo-deny, rustc 1.78.0)
  tools supply-chain  Install or repair cargo-audit and cargo-deny for the project comparison
  tools mutation      Install or repair cargo-nextest and cargo-mutants for the mutation audit
  tools-check         Verify the pinned toolchain, components, and tools, installing nothing
  sha256 FILE...      Print each file's SHA-256 digest through rscrypto
  update [--check | --workspace]
                      Update every lockfile. --workspace keeps compatible locked dependencies after manifest edits.
  update PACKAGE --precise VERSION
                      Move one native package and its required dependencies. Keep standalone Cargo locks.
  update --manifest-path MANIFEST PACKAGE --precise VERSION
                      Update one standalone lockfile. Use fuzz/Cargo.toml or tools/resolve-compare/Cargo.toml.
  dist build [TARGET] Build the release archive for the host or its static Linux target
  release [--override] [NOTES]
                      Check the signed archives of the newest commit of main. Publish them when NOTES names the release
                      notes. --override starts the checks before CI is green, but only a green CI publishes
  fuzz <target>...    Fuzz with libFuzzer and ASan (--all, --seconds N | --runs N, --seed S)
  fixtures ...        Generate workspaces or platform-condition fixtures (generate|cfg)
  oracle --project DIR...   Compare the builds and test outcomes of subrosa with those of Cargo on vendored projects
                            (--features LIST after a project enables them in it; --corpus takes the oracle corpus,
                            and --project NAME one project of it; --plan-only compares the plans and builds nothing,
                            and --large takes the large projects)
  mutants --since REV       Mutation audit since REV (--jobs N, repeat --file GLOB to select files, --filter REGEX, --shard I/N, --list)
  compat list [--count N]   Write the N crates of crates.io with the most downloads (1000) to benches/compat/crates.txt
  migrate PROJECTS [--sr PATH]
                            Import and export each project two times, compare its Cargo metadata, and build it
                            (`pinned` takes the repositories of xtask/src/bench.rs and runs the commands of the migration skill.
                            `pinned:K/N` takes the part K of N of them, and the first part runs those commands)
  skill REPOSITORY [--sr PATH]
                            Let Claude Code migrate the repository with the migration skill, and compare its tests with those of
                            Cargo. `release` needs such a run after a change of the skill, or of what an import or export writes
  supply-chain PROJECTS [--sr PATH]
                            Compare `sr audit` with cargo-deny and cargo-audit, before import, after import and after export
  resolve-compare [PROJECTS] [--index COMMIT] [--sr PATH]
                            Compare the dependency graphs of Subrosa, Cargo and Buck2 for the newest version of each crate
                            on crates.io, or for a list such as tokio,serde@1.0.228. Then build and test 50 crates whose
                            graphs differ, each tool with its own graph. An index commit repeats an earlier run. A graph, a
                            build or a passed test that only Cargo has fails
  compat build PROJECTS [--sr PATH]
                            Compare the builds and each test of Cargo and Subrosa. Use top:N, a list such as
                            tokio,serde@1.0.228, or the part K of N of the crates of `compat list` and the pinned
                            repositories (list:K/N). A build or a passed test that only Cargo has fails. On Linux x64, Buck2
                            builds the crates too. It needs clang, lld and zstd
  compat pull-request (ripgrep | tokio) --sr PATH
                            Compare the time, CPU time, disk space and cache of one pull request with `sr ci`, with the commands of
                            Cargo, with cargo-nextest alone and with sccache. Start it on Linux x64 with
                            .github/run-with-memory --benchmark
  compat editor (ripgrep | tokio | uv)... --sr PATH
                            Compare the answers, the time and the memory of `sr lsp`, rust-analyzer and Rust Glancer on Linux x64.
                            A crash of `sr lsp`, or an answer that a new `sr lsp` does not give, fails
  compat format PROJECTS [tokio | uv | zed]... --sr PATH
                            Compare the texts, the time and the memory of `sr fmt` and `cargo fmt` on Linux x64. Use top:N,
                            list:K/N or a list of crates. A word that `sr fmt` loses, a second run that changes a file, a known
                            issue of rustfmt, or more than half of the CPU time of `cargo fmt` fails. With a repository, start it
                            with .github/run-with-memory --benchmark
  projects PROJECTS         Run migration, resolution and build checks against one selection
  benchmark PREVIOUS [ripgrep | tokio] --sr PATH
                            Compare the time, CPU time, memory and disk space of two release versions of sr and of Cargo. A step
                            that is more than 10% slower in two of at most three runs fails. On Linux, start it with
                            .github/run-with-memory --benchmark
  lab run PROJECTS COMPARISONS HOSTS [--plan] [--local] [--against TOOLS]
                      Compare Cargo and Subrosa. Use comma-separated names, groups or all.
  lab deep hd-lang [--from CRATE]   Check four successive edits
  lab observer PROJECT              Measure the cost of collecting counters
  lab trial ARCHIVE                 Compare the first locked test before import on the signing Mac
  lab study [--count N]             Compare concurrent builds of registry crates
  soak --seed N --hours H [--until STEP] [--least N] [--sr PATH] [--project NAME]
                      The weighted soak of parallel agent work: sr in worktrees of one corpus project, with
                      sampled results checked against clean runs. --until replays a seed up to that step.
                      --least fails a run with fewer than N comparisons, or with no collection of the store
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
    let args: Vec<_> = env::args_os().skip(1).collect();
    if let Some(exit) = subrosa::sys::rt::admission_role(&args) {
        return exit;
    }
    #[cfg(target_os = "macos")]
    if let Some(program) = env::args_os().next()
        && let Some(exit) = subrosa::exec::mac_link(std::path::Path::new(&program), &args)
    {
        return exit;
    }
    // The ecosystem oracle runs this binary as the rustc wrapper of Cargo, and a copy named `rustc` as the rustc of subrosa.
    if let Some(dir) = env::var_os(oracle::RECORD) {
        return oracle::record_run(Path::new(&dir), &args);
    }
    if let Ok(exe) = env::current_exe()
        && exe.file_stem().is_some_and(|stem| stem == "rustc")
    {
        return oracle::shim(&exe, &args);
    }
    match execute(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn execute(args: Vec<OsString>) -> Result<(), String> {
    let text = |args: std::vec::IntoIter<OsString>| {
        args.map(|arg| {
            arg.into_string()
                .map_err(|arg| format!("this command requires a Unicode argument: {arg:?}"))
        })
        .collect::<Result<Vec<_>, _>>()
    };
    let mut args = args.into_iter();
    let verb = args.next().unwrap_or_else(|| "--help".into());
    let verb = verb.to_str().ok_or("the command name must be Unicode")?;
    match verb {
        "-h" | "--help" => {
            print!("{USAGE}");
            return Ok(());
        }
        "sha256" => return sha256(args.as_slice()),
        "dist" => return dist::run(args.as_slice()),
        "unicode" => return unicode::run(args.as_slice()),
        "fix" => return gate::fix(args.as_slice()),
        "test" => return gate::test(args.as_slice()),
        _ => {}
    }
    let args = text(args)?;
    match verb {
        "compat" => compat::run(&args),
        "supply-chain" => compat::projects("supply-chain", &args),
        "migrate" => compat::projects("migration", &args),
        "skill" => compat::projects("skill", &args),
        "resolve-compare" => compat::projects("resolution", &args),
        "projects" => compat::projects("all", &args),
        "benchmark" => compat::projects("benchmark", &args),
        "gate" => gate::run(&args),
        "tools" => toolchain::install(&args),
        "tools-check" => toolchain::run(&args),
        "update" => update::run(&args),
        "fixtures" => fixtures::run(&args),
        "fuzz" => fuzz::run(&args),
        "lab" => lab::run(&args),
        "mutants" => mutants::run(&args),
        "oracle" => oracle::run(&args),
        "release" => release::run(&args),
        "soak" => soak::run(&args),
        other => Err(format!("unknown command `{other}`\n\n{USAGE}")),
    }
}

fn sha256(paths: &[OsString]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("sha256 requires at least one file path".to_owned());
    }
    for path in paths {
        let path = Path::new(path);
        let mut hash = subrosa::digest::Sha256Stream::default();
        std::fs::File::open(path)
            .and_then(|mut file| {
                subrosa::digest::absorb(&mut file, |bytes| {
                    hash.update(bytes);
                    Ok(())
                })
            })
            .map_err(run::named(path))?;
        println!("{}  {}", hash.digest(), path.display());
    }
    Ok(())
}
