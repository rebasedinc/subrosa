//! `cargo xtask mutants --since <rev> [--jobs N] [--out DIR] [--file GLOB]... [--filter REGEX] [--shard I/N] [--list]`: a focused mutation audit.
//! cargo-mutants mutates changed code in `src/`. Nextest runs each mutant's tests, three mutants at a time by default.
//! Each audit requires the pinned cargo-mutants release.
//! `cargo xtask mutants leaves` checks the leaf count and hash against their behavioral test.
//!
//! The audit tests a local clone of `HEAD` in `<out>/tree`. One worker runs in this clone.
//! When the audit uses multiple workers, each copies a warm build. Builds omit debug info.
//! Capped rustc lints permit lint-only mutants, such as unused parameters, to compile. Tests determine their outcome.
//! One pass runs the selected mutants. Missing outcomes, missed mutants, and timeouts fail the audit.

use std::{
    borrow::Cow,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use crate::run::{self, named, read, root, step, write};
use subrosa::format::json::{Event, Reader};

/// The release of cargo-mutants that the audit takes (owner approval, 2026-10-07).
pub(crate) const VERSION: &str = "27.1.0";

/// The outcomes of cargo-mutants, by the name of the file that lists them.
const OUTCOMES: [&str; 4] = ["caught", "missed", "timeout", "unviable"];

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let usage = "usage: cargo xtask mutants leaves | --since <rev> [--jobs N] [--out DIR] [--file GLOB]... [--filter REGEX] [--shard I/N] [--list]";
    let leaves = args == ["leaves"];
    let (mut since, mut jobs, mut out) = (None, "3", root().join("target/mutants"));
    let (mut filter, mut shard, mut list) = (None, None, false);
    let mut files = Vec::new();
    let args = if leaves {
        since = Some("initial");
        jobs = "1";
        files.push("src/digest.rs");
        filter = Some("Leaves::(count|hash)");
        &[][..]
    } else {
        args
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--list" {
            list = true;
            continue;
        }
        let value = args.next().ok_or(usage)?;
        match arg.as_str() {
            "--since" => since = Some(value.as_str()),
            "--jobs" if value.parse::<u16>().is_ok_and(|jobs| jobs > 0) => jobs = value.as_str(),
            "--jobs" => return Err(format!("`--jobs` takes a count above 0, not `{value}`\n{usage}")),
            "--shard" => shard = Some(value.as_str()),
            "--out" => out = PathBuf::from(value),
            "--file" => files.push(value.as_str()),
            "--filter" => filter = Some(value.as_str()),
            _ => return Err(format!("unknown flag `{arg}`\n{usage}")),
        }
    }
    let since = since.ok_or(usage)?;
    // The audit runs in the clone, so a relative `--out` would name another directory there.
    let out = std::path::absolute(&out).map_err(named(&out))?;
    let found = run::output(&mut run::cargo(&["mutants", "--version"])).unwrap_or_default();
    if found != format!("cargo-mutants {VERSION}") {
        return Err(format!(
            "the audit needs cargo-mutants {VERSION}, found `{found}`. Run cargo xtask tools mutation."
        ));
    }
    let tree = out.join("tree");
    // Only what an earlier audit wrote goes: `--out` may name a directory that holds other files.
    if let Err(error) = fs::remove_dir_all(&tree)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(format!("{}: {error}", tree.display()));
    }
    fs::create_dir_all(&out).map_err(named(&out))?;
    step(
        "clone HEAD",
        run::git(root())
            .args(["clone", "--quiet", "--local"])
            .arg(root())
            .arg(&tree),
    )?;
    // The first release can audit the full source against Git's empty tree.
    let base = if since == "initial" {
        run::output(
            run::git(&tree)
                .args(["hash-object", "-w", "-t", "tree", "--stdin"])
                .stdin(std::process::Stdio::null()),
        )?
    } else {
        run::output(run::git(&tree).args([
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{since}^{{commit}}"),
        ]))?
    };
    let diff = run::output(run::git(&tree).args(["diff", &base, "HEAD", "--", "src"]))?;
    let patch = out.join("since.diff");
    write(&patch, format!("{diff}\n"))?;
    let patch = patch.display().to_string();
    let output = out.display().to_string();
    let mut args = vec![
        "mutants",
        "--in-diff",
        &patch,
        "--test-tool",
        "nextest",
        "--cargo-arg=--locked",
        "--baseline",
        "run",
        "--cap-lints",
        "true",
        "--colors",
        "never",
        "--line-col",
        "true",
        "--timeout-multiplier",
        "2",
        "--output",
        &output,
    ];
    // The audit owns this clone. One worker can reuse its baseline build in place.
    if jobs == "1" {
        args.push("--in-place");
    } else {
        args.extend(["--jobs", jobs, "--copy-target", "true"]);
    }
    if leaves {
        args.extend([
            "--cargo-arg=--lib",
            "--cargo-test-arg=--filterset=test(=digest::tests::leaves_hash_to_the_digest_of_the_whole_input)",
        ]);
    }
    for file in files {
        args.extend(["--file", file]);
    }
    if let Some(filter) = filter {
        args.extend(["--re", filter]);
    }
    if let Some(shard) = shard {
        args.extend(["--shard", shard]);
    }
    let selected = run::output(debugless(&mut run::cargo_in(&tree, &args)).arg("--list"))?;
    write(out.join("selected.txt"), &selected)?;
    if selected.is_empty() {
        return Err("no mutants selected. Check --since, --file, and --filter.".to_owned());
    }
    if leaves
        && (selected.lines().count() > 6
            || !["Leaves::count", "Leaves::hash"]
                .iter()
                .all(|name| selected.contains(name)))
    {
        return Err("the leaf audit requires mutations of both operations and at most six mutations".to_owned());
    }
    // Version 27.1.0 bypasses regex filters when it creates struct-field deletions.
    if filter.is_some() && selected.lines().any(|name| name.contains(": delete field ")) {
        return Err(
            "cargo-mutants cannot filter struct-field deletions by name. Select owner paths with --file.".to_owned(),
        );
    }
    if list {
        return Ok(());
    }
    if jobs != "1" {
        step(
            "warm build",
            debugless(&mut run::cargo_in(
                &tree,
                &["nextest", "run", "--locked", "--no-run", "--package", "subrosa"],
            )),
        )?;
    }
    eprintln!("── cargo mutants since {since}");
    let status = debugless(&mut run::cargo_in(&tree, &args))
        .status()
        .map_err(|error| format!("could not start cargo-mutants: {error}"))?;
    // 2 and 3 report missed mutants and timeouts. Other failures cannot qualify a report.
    if !matches!(status.code(), Some(0 | 2 | 3)) {
        return Err(format!("cargo-mutants failed ({status})"));
    }
    let required = if leaves {
        selected.lines().count()
    } else {
        usize::from(shard.is_none())
    };
    report(&out.join("mutants.out"), &selected, required)?;
    if !status.success() {
        return Err(format!("cargo-mutants failed ({status})"));
    }
    Ok(())
}

/// `command` with no debug info in the profiles that tests build.
fn debugless(command: &mut Command) -> &mut Command {
    command
        .env_remove("CARGO_MUTANTS_JOBS")
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .env("CARGO_PROFILE_TEST_DEBUG", "0")
}

/// Requires one outcome per selected mutant. A timeout is incomplete evidence, never a caught mutant.
fn report(dir: &Path, selected: &str, required: usize) -> Result<(), String> {
    let mut actual = Vec::new();
    let mut counts = [0; 4];
    for (outcome, count) in OUTCOMES.iter().zip(&mut counts) {
        let path = dir.join(format!("{outcome}.txt"));
        let text = read(&path)?;
        *count = text.lines().count();
        actual.extend(text.lines().map(str::to_owned));
    }
    let mut expected: Vec<&str> = selected.lines().collect();
    expected.sort_unstable();
    actual.sort();
    if expected.is_empty() || actual != expected {
        return Err("mutation outcomes do not match the selection. Inspect selected.txt and mutants.out.".to_owned());
    }
    let [caught, missed, timeout, unviable] = counts;
    eprintln!("   {caught} caught, {missed} missed, {timeout} timed out, {unviable} unviable");
    if caught < required || missed != 0 || timeout != 0 {
        return Err(format!("mutation audit incomplete: inspect {}", dir.display()));
    }
    let path = dir.join("outcomes.json");
    let text = read(&path)?;
    completed(&text, [caught + unviable + 1, caught + 1]).map_err(named(&path))?;
    Ok(())
}

/// Checks the native phase records of cargo-mutants 27.1.0, in their serialized field order.
/// Nextest returns 101 for build failure and 100 for test failure. Other failures cannot establish detection.
fn completed(text: &str, expected: [usize; 2]) -> Result<(), String> {
    let invalid = || "mutation run is incomplete or has an infrastructure failure. Inspect its logs.".to_owned();
    let json_error = |error: subrosa::format::json::Error| error.message();
    let mut reader = Reader::new(text.as_bytes()).map_err(json_error)?;
    let (mut phase, mut ended, mut counts) = (None, false, [0; 2]);
    while let Some(event) = reader.next_event().map_err(json_error)? {
        let Event::Key(key) = event else { continue };
        if key.is("end_time") {
            ended = reader
                .next_string::<Cow<'_, str>>()
                .is_some_and(|time| !time.is_empty());
        } else if key.is("phase") {
            if phase.is_some() {
                return Err(invalid());
            }
            phase = Some(match reader.next_string::<Cow<'_, str>>().as_deref() {
                Some("Build") => 0,
                Some("Test") => 1,
                _ => return Err(invalid()),
            });
        } else if key.is("process_status") {
            let phase = phase.take().ok_or_else(invalid)?;
            match reader.next_event().map_err(json_error)? {
                Some(Event::Str(status)) if status.is("Success") => {}
                Some(Event::ObjectStart) => {
                    if !matches!(reader.next_event().map_err(json_error)?, Some(Event::Key(key)) if key.is("Failure"))
                        || reader.next_u64() != Some([101, 100][phase])
                        || !matches!(reader.next_event().map_err(json_error)?, Some(Event::ObjectEnd))
                    {
                        return Err(invalid());
                    }
                }
                _ => return Err(invalid()),
            }
            counts[phase] += 1;
        }
    }
    if !ended || phase.is_some() || counts != expected {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{OUTCOMES, completed, report};
    use crate::scratch::Scratch;
    use std::fs;

    /// Each selected mutant needs one outcome. Missing files, missing names, and duplicate names must fail.
    /// The literal names stand for two selected guards. Counts alone cannot distinguish the duplicate case.
    #[test]
    fn outcomes_cover_the_selected_mutants_once() {
        let dir = Scratch::new("mutation-outcomes").unwrap();
        for outcome in OUTCOMES {
            fs::write(dir.join(format!("{outcome}.txt")), "").unwrap();
        }
        let caught = dir.join("caught.txt");
        fs::write(&caught, "limit\nguard\n").unwrap();
        fs::write(
            dir.join("outcomes.json"),
            native_outcomes(&["{\"Failure\":100}", "{\"Failure\":100}"]),
        )
        .unwrap();
        assert_eq!(report(&dir, "guard\nlimit", 2), Ok(()));
        for names in ["", "guard\n", "guard\nguard\n", "guard\nother\n"] {
            fs::write(&caught, names).unwrap();
            assert_eq!(
                report(&dir, "guard\nlimit", 2),
                Err("mutation outcomes do not match the selection. Inspect selected.txt and mutants.out.".to_owned())
            );
        }
        fs::write(&caught, "guard\nlimit\n").unwrap();
        let missing = dir.join("timeout.txt");
        fs::remove_file(&missing).unwrap();
        let error = report(&dir, "guard\nlimit", 2).unwrap_err();
        assert!(error.starts_with(&format!("{}:", missing.display())), "{error}");
    }

    /// A timeout cannot establish detection. A missed mutant or an entirely unviable selection cannot pass either.
    /// The fixture supplies timeout, missed, and unviable outcomes. Each selection must return the incomplete-
    /// audit error.
    #[test]
    fn incomplete_detection_fails() {
        let dir = Scratch::new("mutation-detection").unwrap();
        for names in [
            ["guard\n", "limit\n", "", ""],
            ["guard\n", "", "limit\n", ""],
            ["guard\n", "", "", "limit\n"],
            ["", "", "", "guard\nlimit\n"],
        ] {
            for (outcome, names) in OUTCOMES.iter().zip(names) {
                fs::write(dir.join(format!("{outcome}.txt")), names).unwrap();
            }
            assert_eq!(
                report(&dir, "guard\nlimit", 2),
                Err(format!("mutation audit incomplete: inspect {}", dir.display()))
            );
        }
    }

    /// Native Nextest test failures establish detection. Setup failures, empty runs, and unfinished reports do not.
    /// The fixture supplies each native exit record by hand. Only a completed test failure qualifies as
    /// detection.
    #[test]
    fn nextest_infrastructure_failures_cannot_count_as_caught() {
        assert_eq!(completed(&native_outcomes(&["{\"Failure\":100}"]), [2, 2]), Ok(()));
        for status in [
            "{\"Failure\":104}",
            "{\"Failure\":105}",
            "{\"Failure\":4}",
            "\"Timeout\"",
            "\"Other\"",
        ] {
            assert_eq!(
                completed(&native_outcomes(&[status]), [2, 2]),
                Err("mutation run is incomplete or has an infrastructure failure. Inspect its logs.".to_owned())
            );
        }
        for text in [
            "{}".to_owned(),
            native_outcomes(&[]),
            native_outcomes(&["{\"Failure\":100}"]).replace("\"done\"", "null"),
        ] {
            assert_eq!(
                completed(&text, [2, 2]),
                Err("mutation run is incomplete or has an infrastructure failure. Inspect its logs.".to_owned())
            );
        }
    }

    /// Native report fields read by the runner. The baseline succeeds before the supplied mutant test statuses.
    fn native_outcomes(statuses: &[&str]) -> String {
        let scenarios: Vec<String> = std::iter::once("\"Success\"")
            .chain(statuses.iter().copied())
            .map(|status| {
                format!(
                    "{{\"phase_results\":[{{\"phase\":\"Build\",\"process_status\":\"Success\"}},\
                     {{\"phase\":\"Test\",\"process_status\":{status}}}]}}"
                )
            })
            .collect();
        format!("{{\"outcomes\":[{}],\"end_time\":\"done\"}}", scenarios.join(","))
    }
}
