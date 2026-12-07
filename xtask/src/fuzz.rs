//! `cargo xtask fuzz`: `sr fuzz` of this checkout builds the fuzz crates of `fuzz/` with the coverage of libFuzzer and
//! AddressSanitizer, then runs a campaign of each. New inputs go to the scratch corpus of `sr`. The
//! committed seeds in `fuzz/corpus/<target>/` are only read. Each input that a campaign finds goes to
//! `fuzz/artifacts/<target>/`. Fix its cause, then copy it into the committed corpus as a regression.

use std::{collections::BTreeSet, fs, path::Path};

use crate::{
    manifest,
    oracle::Json,
    run::{Sr, named, read, root, step},
};

/// The seed for deterministic runs when none is given.
pub(crate) const DEFAULT_SEED: u64 = 1;

/// The executions of each target of `--runs push` (owner, 2026-10-28), which the readiness campaign of v0.1 runs
/// (CONTRIBUTING.md, Long gates). A target runs 2,000,000 times. A slower target runs the count that the runner
/// `linux-x64-ci` (Zen 4) runs in about 60 s. A manual run of `fuzz.yml` runs 2,000,000 of each target.
const PUSH: &[(&str, u64)] = &[
    ("cfg", 1_700_000),
    ("deflate", 28_000),
    ("depinfo", 1_400_000),
    ("directives", 1_700_000),
    ("gzip", 55_000),
    ("h1", 1_000_000),
    ("h2", 165_000),
    ("hpack", 840_000),
    ("index", 1_300_000),
    ("lock", 1_500_000),
    ("log", 18_000),
    ("manifest", 11_000),
    ("render", 420_000),
    ("state", 130_000),
    ("tar", 760_000),
    ("toml_edit", 1_400_000),
    ("xz", 14_000),
];

/// Every fuzz target: the `[[bin]]`s of `fuzz/Cargo.toml`, in the order
/// `--all` runs them.
pub(crate) fn targets() -> Result<Vec<String>, String> {
    manifest::read(&root().join("fuzz/Cargo.toml"), |document| {
        let bins = manifest::keyed(document.array(document.root(), "bin"), "bin")?.ok_or("no [[bin]] targets")?;
        document
            .items(bins)
            .map(|bin| {
                let name = match &bin.value {
                    subrosa::format::toml::Value::Table(bin) => manifest::keyed(document.string(bin, "name"), "name")?,
                    _ => None,
                };
                name.map(str::to_owned)
                    .ok_or_else(|| "a [[bin]] has no name".to_owned())
            })
            .collect()
    })
}

/// The fuzz workspace agrees with itself. Each target has a committed corpus, which `sr test kind:fuzz` replays on each
/// lane. Each corpus has a target, and so does each count of [`PUSH`]. The oracle of the differential target is the
/// exact `semver` that generated `tests/fixtures/semver`, so the fuzz workspace and `tools/semver-oracle` pin the same
/// version.
pub(crate) fn check() -> Result<(), String> {
    eprintln!("── fuzz workspace");
    let declared: BTreeSet<_> = targets()?.into_iter().collect();
    let corpus_dir = root().join("fuzz/corpus");
    let mut corpora = BTreeSet::new();
    for entry in fs::read_dir(&corpus_dir).map_err(named(&corpus_dir))? {
        let entry = entry.map_err(named(&corpus_dir))?;
        if entry.file_type().map_err(named(entry.path()))?.is_dir() {
            corpora.insert(entry.file_name().to_string_lossy().into_owned());
        }
    }
    if declared != corpora {
        return Err(format!(
            "fuzz/Cargo.toml declares targets {declared:?}, fuzz/corpus/ has corpora for {corpora:?}"
        ));
    }
    if let Some((stale, _)) = PUSH.iter().find(|(name, _)| !declared.contains(*name)) {
        return Err(format!(
            "xtask/src/fuzz.rs gives a push count to `{stale}`, which is no fuzz target"
        ));
    }
    let pin = |path: &str, table: &str, name: &str| {
        manifest::read(&root().join(path), |document| {
            let dependencies = manifest::keyed(document.table(document.root(), table), table)?;
            let pin = match dependencies {
                Some(dependencies) => manifest::keyed(document.string(dependencies, name), name)?,
                None => None,
            };
            pin.map(str::to_owned)
                .ok_or_else(|| format!("no `{name}` in [{table}]"))
        })
    };
    let fuzzed = pin("fuzz/Cargo.toml", "dependencies", "semver")?;
    let generated = pin("tools/semver-oracle/Cargo.toml", "dependencies", "semver")?;
    if fuzzed != generated || !fuzzed.starts_with('=') {
        return Err(format!(
            "the fuzz workspace pins semver `{fuzzed}` and tools/semver-oracle `{generated}`; both must pin the same exact version"
        ));
    }
    eprintln!(
        "   {} targets, each with a corpus; oracle semver {fuzzed}",
        declared.len()
    );
    Ok(())
}

/// How long each target fuzzes.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Budget {
    /// Explore for this many seconds, growing the scratch corpus across
    /// runs. Results depend on machine speed.
    Seconds(u64),
    /// Exactly this many executions of each target from a new scratch corpus,
    /// with a fixed seed. The same binary and committed corpus always run the
    /// same inputs, so a failure reproduces with the same command. `ci` uses
    /// this.
    Runs { runs: Runs, seed: u64 },
}

/// The executions of each target of [`Budget::Runs`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum Runs {
    /// This many of each target.
    Each(u64),
    /// The count of each target of [`PUSH`] (`--runs push`).
    Push,
}

impl Runs {
    fn of(self, target: &str) -> u64 {
        match self {
            Self::Each(runs) => runs,
            Self::Push => (PUSH.iter())
                .find(|(name, _)| *name == target)
                .map_or(2_000_000, |&(_, runs)| runs),
        }
    }
}

pub(crate) struct Options {
    pub(crate) targets: Vec<String>,
    pub(crate) budget: Budget,
}

/// The count or seed that the flag or variable `name` gives as `value`.
pub(crate) fn number(name: &str, value: &str) -> Result<u64, String> {
    value.parse().map_err(|_| format!("{name}: `{value}` is not a number"))
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let known = targets()?;
    let mut targets = Vec::new();
    let mut seconds = None;
    let mut runs = None;
    let mut seed = DEFAULT_SEED;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--all" => targets.clone_from(&known),
            "--seconds" => seconds = Some(number(arg, value()?)?),
            "--runs" => {
                runs = Some(match value()?.as_str() {
                    "push" => Runs::Push,
                    count => Runs::Each(number(arg, count)?),
                });
            }
            "--seed" => seed = number(arg, value()?)?,
            target if known.iter().any(|known| known == target) => targets.push(target.to_owned()),
            other => {
                return Err(format!(
                    "unknown fuzz argument `{other}`; targets are {}",
                    known.join(", ")
                ));
            }
        }
    }
    let budget = match (seconds, runs) {
        (Some(_), Some(_)) => return Err("`--seconds` and `--runs` are exclusive; give one".to_owned()),
        (None, Some(runs)) => Budget::Runs { runs, seed },
        (Some(seconds), None) => Budget::Seconds(seconds),
        (None, None) => Budget::Seconds(60),
    };
    if targets.is_empty() {
        return Err(format!(
            "usage: cargo xtask fuzz <target>... | --all [--seconds N | --runs N|push [--seed S]]\ntargets: {}",
            known.join(", ")
        ));
    }
    fuzz(&sr()?, &Options { targets, budget })
}

/// The `sr` of this checkout, with the store `target/fuzz/store`, which each later run on the checkout takes again.
pub(crate) fn sr() -> Result<Sr, String> {
    let dir = root().join("target/fuzz");
    Sr::build("cargo builds sr", &dir, &dir.join("store"))
}

/// Runs one `sr --format json fuzz` of the package `subrosa-fuzz` for each budget of the targets of `options`, in the
/// order of the targets. `--runs` gives each campaign a new scratch corpus, the seed, and `-reload=0`, so the same
/// command runs the same inputs. The records of the `n`th run go to `target/fuzz/fuzz-<n>.jsonl`,
/// and [`report`] reads them, also after a failure.
pub(crate) fn fuzz(sr: &Sr, options: &Options) -> Result<(), String> {
    let mut groups: Vec<(String, Vec<&str>)> = Vec::new();
    for target in &options.targets {
        let budget = match options.budget {
            Budget::Seconds(seconds) => format!("--seconds {seconds}"),
            Budget::Runs { runs, seed } => format!("--runs {} --seed {seed}", runs.of(target)),
        };
        match groups.iter_mut().find(|(held, _)| *held == budget) {
            Some((_, targets)) => targets.push(target),
            None => groups.push((budget, vec![target])),
        }
    }
    for (at, (budget, targets)) in groups.iter().enumerate() {
        let words: Vec<&str> = (["--format", "json", "fuzz", "--locked", "-p", "subrosa-fuzz"].into_iter())
            .chain(budget.split(' '))
            .chain(targets.iter().copied())
            .collect();
        let mut command = sr.command(&words);
        if cfg!(target_os = "macos") {
            // LeakSanitizer is not supported on macOS.
            command.env("ASAN_OPTIONS", "detect_leaks=0");
        }
        let records = root().join(format!("target/fuzz/fuzz-{at}.jsonl"));
        let file = fs::File::create(&records).map_err(named(&records))?;
        let ran = step(
            &format!("fuzz {} crates: {budget}", targets.len()),
            command.stdout(file),
        );
        let reported = report(&records, &root().join("fuzz/artifacts"));
        ran.and(reported)?;
    }
    Ok(())
}

/// Reads the records of `sr --format json fuzz` in `records`. It prints the text of each diagnostic: as rustc rendered
/// it, or as `severity[code]: message` with each note and help. It copies each input that a campaign found into
/// `<artifacts>/<crate>/<file name of its blob>`, from `path` of `found` of its `test` record, as a file that the owner
/// can write. `fuzz.yml` uploads `fuzz/artifacts/`.
fn report(records: &Path, artifacts: &Path) -> Result<(), String> {
    let text = read(records)?;
    for (at, line) in text.lines().enumerate() {
        let at = format!("{}:{}", records.display(), at + 1);
        let record = Json::parse(line).map_err(|error| format!("{at}: {error}"))?;
        let invalid = || format!("{at}: a `test` record names no crate, or an input with no file");
        match record.get("type").text() {
            "diagnostic" => match record.get("message") {
                Json::Text(message) => {
                    let (severity, code) = (record.get("severity").text(), record.get("code").text());
                    eprintln!("{severity}[{code}]: {message}");
                    for note in record.get("notes").items() {
                        eprintln!("  = note: {}", note.text());
                    }
                    for help in record.get("help").items() {
                        eprintln!("  = help: {}", help.text());
                    }
                }
                rustc => eprint!("{}", rustc.get("rendered").text()),
            },
            "test" => {
                let Json::Text(krate) = record.get("crate") else {
                    return Err(invalid());
                };
                let found = match record.get("found") {
                    Json::Array(found) => found.as_slice(),
                    Json::Null => &[],
                    _ => return Err(invalid()),
                };
                let dir = artifacts.join(krate);
                for found in found {
                    let found = Path::new(found.get("path").text());
                    let copy = dir.join(found.file_name().ok_or_else(invalid)?);
                    // The blob is sealed. A copy from its bytes takes the mode of a new file, so a later run that finds
                    // the same input writes it again.
                    fs::create_dir_all(&dir)
                        .and_then(|()| std::io::copy(&mut fs::File::open(found)?, &mut fs::File::create(&copy)?))
                        .map_err(|error| format!("{} to {}: {error}", found.display(), copy.display()))?;
                    eprintln!(
                        "   copied the found input `{}` to `{}`",
                        found.display(),
                        copy.display()
                    );
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::report;
    use crate::scratch::Scratch;

    /// Contract: `cargo xtask fuzz` copies each input of `found` of a `test` record of `sr fuzz`
    /// from its `path` to `<artifacts>/<crate>/<file name of its blob>`, where `fuzz.yml` uploads it. Records of other
    /// types come before it, such as a diagnostic of rustc with nested objects. The blob is read-only, as the store seals
    /// it, and a second report of the same records, as a later campaign that finds the same input, passes too. Catches
    /// a copy from `blob`, which is a digest and no file, a read that fails on the nested objects of a diagnostic of
    /// rustc, another directory, and a copy that keeps the mode of the blob, so a later run cannot write it again.
    /// Oracle: the records, in the format of `sr fuzz`, and the bytes, by hand.
    #[test]
    fn a_found_input_goes_to_the_artifacts_of_its_crate() {
        let dir = Scratch::new("fuzz-report").unwrap();
        let blob = dir.join("4f2a");
        fs::write(&blob, "crash boom").unwrap();
        let mut sealed = fs::metadata(&blob).unwrap().permissions();
        sealed.set_readonly(true);
        fs::set_permissions(&blob, sealed).unwrap();
        let path = format!("{:?}", blob.to_str().unwrap());
        let records = [
            r#"{"type":"actions","crates":["boom","lex"]}"#.to_owned(),
            r#"{"type":"diagnostic","reason":"compiler-message","crate":"boom","message":{"message":"unused","code":{"code":"dead_code"},"children":[{"message":"note"}],"rendered":"warning: unused\n"}}"#.to_owned(),
            r#"{"type":"diagnostic","severity":"error","code":"SR5062","message":"the campaign failed","notes":["its seed is 1"],"help":["fix the cause"]}"#.to_owned(),
            format!(
                r#"{{"type":"test","package":"subrosa-fuzz","crate":"boom","counters":{{"runs":5}},"found":[{{"kind":"crash","blob":"b3","path":{path}}}]}}"#
            ),
            r#"{"type":"test","package":"subrosa-fuzz","crate":"lex","counters":{"runs":5},"found":[]}"#.to_owned(),
        ];
        let file = dir.join("fuzz-0.jsonl");
        fs::write(&file, records.join("\n")).unwrap();
        let artifacts = dir.join("artifacts");
        let reports = [report(&file, &artifacts), report(&file, &artifacts)];
        let crates: Vec<_> = (fs::read_dir(&artifacts).unwrap())
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(
            (reports, crates, fs::read_to_string(artifacts.join("boom/4f2a")).ok()),
            ([Ok(()), Ok(())], vec!["boom".to_owned()], Some("crash boom".to_owned()))
        );
    }
}
