//! Coverage: the counter files of each instrumented process, their merge, and the reports of
//! `sr test --coverage <format>`.

use std::{
    ffi::OsString,
    io::Read as _,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::{Report, action::Exec, report, runner::RunUnit, store_error, target_dir};
use crate::{
    diagnostic::Diagnostic,
    engine::{Cx, Failure, inputs::DirEntries},
    plan::{Request, Unit, Units},
    project::Load,
    store::Operation,
    sys::{
        fs::slashed,
        process::{self, ProcessResult, ProcessSpec, Status},
    },
    toolchain::{self, Selection, Tool, Toolchain},
};

/// A report of `sr test --coverage <format>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    /// `lcov.info`, from `llvm-cov export -format=lcov`.
    Lcov,
    /// `coverage.json`, from `llvm-cov export -format=text`.
    Json,
    /// `html/`, from `llvm-cov show -format=html`.
    Html,
}

impl Coverage {
    /// Each format, in the order of its value on the command line.
    pub const ALL: [Self; 3] = [Self::Lcov, Self::Json, Self::Html];

    /// Its value on the command line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lcov => "lcov",
            Self::Json => "json",
            Self::Html => "html",
        }
    }

    /// Its file in the directory of the profile in `target/`.
    const fn file(self) -> &'static str {
        match self {
            Self::Lcov => "lcov.info",
            Self::Json => "coverage.json",
            Self::Html => "html",
        }
    }
}

/// What the merge of an instrumented run gave.
#[derive(Debug, Default)]
pub struct Merged {
    /// Each report that the run wrote, by its path from the root, with `/`.
    pub reports: Vec<String>,
    /// The lines and the functions that ran, each with its count, from the lcov report. `None` with no lcov report.
    pub counts: Option<Counts>,
    /// SR5061 for a run with no counter file, and SR5060 for a tool that failed.
    pub diagnostics: Vec<Diagnostic>,
}

/// The covered lines and functions of an lcov report, each against its count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Lines that ran (`LH`), and lines with code (`LF`).
    pub lines: [u64; 2],
    /// Functions that ran (`FNH`), and functions (`FNF`).
    pub functions: [u64; 2],
}

/// The filter of each report: the default filter of cargo-llvm-cov 0.9 below the root, for a path relative to the root.
/// It takes the separator of each host.
const FILTER: &str = r"(^|[/\\])(tests|examples|benches)[/\\]|(^|[/\\])(tests\.rs|[0-9a-zA-Z_-]+[_-]tests\.rs)$";

/// The variable of each process of an instrumented binary in the operation whose private directory is `operation`. Each
/// binary signature takes a pool of eight counter files, which each process adds to under a file lock (`%8m`).
pub(super) fn variable(operation: &Path) -> (OsString, OsString) {
    let mut pattern = counters(operation).into_os_string();
    pattern.push(std::path::MAIN_SEPARATOR_STR);
    pattern.push("%8m.profraw");
    ("LLVM_PROFILE_FILE".into(), pattern)
}

fn counters(operation: &Path) -> PathBuf {
    operation.join("counters")
}

/// SR2009 when a target of an instrumented unit of `units` has no profile runtime in the view `sysroot`. The runtime is
/// the `libprofiler_builtins-*.rlib` of its standard library. Without it, rustc stops each compile with E0463. The
/// listing of each directory is an engine input, so a warm build lists nothing.
///
/// # Errors
///
/// SR2009, and the errors of a listing.
pub(super) async fn runtime(cx: &mut Cx<'_>, (units, sysroot): (&Units, &Path)) -> Result<(), Failure> {
    let mut triples: Vec<String> = Vec::new();
    {
        let names = cx.names().read();
        for unit in units
            .units
            .iter()
            .filter(|unit| units.codegen[unit.codegen.index()].coverage)
        {
            let triple = names.text(unit.triple);
            if !triples.iter().any(|known| known == triple) {
                triples.push(triple.to_owned());
            }
        }
    }
    for triple in triples {
        let dir = sysroot.join("lib/rustlib").join(&triple).join("lib");
        let listed = cx.get::<DirEntries>(&dir).await?;
        let found = listed.as_ref().as_ref().is_some_and(|entries| {
            entries.into_iter().any(|entry| {
                let name = entry.name.as_encoded_bytes();
                name.starts_with(b"libprofiler_builtins-") && name.ends_with(b".rlib")
            })
        });
        if !found {
            let message = format!("the standard library of `{triple}` has no profile runtime");
            let error = Diagnostic::error("SR2009", message)
                .note("`-C instrument-coverage` links `profiler_builtins`, which the toolchain ships for this target")
                .help("measure coverage on a target whose standard library holds it, such as the host");
            return Err(vec![error]);
        }
    }
    Ok(())
}

/// Merges the counter files of the instrumented run units of `exec`, the run of `request`, into
/// `target/<profile>/coverage.profdata`. Then writes each report that `sr test --coverage` asks for, and gives what it
/// wrote to the `Report`. A plan with no instrumented run unit merges nothing.
///
/// # Errors
///
/// The errors of the toolchain and of the store. A tool that fails is a diagnostic of the result, and the runs keep their
/// outcomes.
pub(super) async fn merge(cx: &mut Cx<'_>, request: &Request, exec: &Exec<'_>) -> Result<(), Failure> {
    let objects = objects(exec);
    if objects.is_empty() {
        return Ok(());
    }
    let formats: Vec<Coverage> = (cx.lent::<Report>().and_then(|report| report.tests.as_ref()))
        .map(|tests| tests.coverage.clone())
        .unwrap_or_default();
    let operation = match &exec.operation {
        Some(operation) => Arc::clone(operation),
        None => {
            let shared = Arc::clone(&exec.shared);
            (cx.runtime().blocking(0, move || shared.operation()).await).map_err(|error| vec![store_error(&error)])?
        }
    };
    let dir = counters(operation.dir());
    let listed = cx.runtime().blocking(0, move || -> std::io::Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        match std::fs::read_dir(&dir) {
            Ok(entries) => {
                for entry in entries {
                    files.push(entry?.path());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        files.sort();
        Ok(files)
    });
    let counted = listed.await.map_err(|error| vec![store_error(&error)])?;
    let mut merged = Merged::default();
    let units = exec.units;
    let covered = (units.units.iter()).position(|unit| units.codegen[unit.codegen.index()].coverage);
    let at = covered.map_or(0, |unit| exec.lowering.compiler_at(&units.units[unit]));
    let compiler = &exec.lowering.compilers[at];
    let mut apart: Vec<&Unit> = (exec.tests.iter())
        .map(|test| &units.units[test.unit()])
        .filter(|unit| unit.compiler != compiler.name)
        .collect();
    apart.dedup_by_key(|unit| unit.package);
    let outline = cx.get::<Load>(&exec.project).await?;
    for unit in apart {
        let package = exec.names.read().text(unit.package).to_owned();
        let domain = &outline.domains[unit.compiler];
        let warning = Diagnostic::warning(
            "SR4034",
            format!("the report holds no coverage of the tests of `{package}`"),
        );
        merged.diagnostics.push(match &domain.profile {
            Some(profile) => warning.note(format!(
                "`[domains.{}]` builds them in the profile `{profile}`",
                domain.name
            )),
            None => warning
                .note("another compiler builds them, and one report holds the counters of one compiler")
                .help(format!(
                    "run `sr test -p {package} --coverage <format>` for a report of their own"
                )),
        });
    }
    if counted.is_empty() {
        let warning = Diagnostic::warning(
            "SR5061",
            "the coverage run wrote no counter file, so it writes no report",
        )
        .note("no process of an instrumented binary ended");
        merged.diagnostics.push(warning);
        return kept(cx, merged);
    }
    let toolchain = cx.get::<crate::toolchain::Find>(&compiler.selection).await?;
    let profdata = tool(cx, (&compiler.selection, &toolchain), "llvm-profdata").await?;
    let llvm_cov = tool(cx, (&compiler.selection, &toolchain), "llvm-cov").await?;
    let out = target_dir(
        &exec.project.out_of(&exec.root),
        request.target.as_deref(),
        &request.profile,
    );
    let data = out.join("coverage.profdata");
    let made = {
        let out = out.clone();
        cx.runtime().blocking(0, move || std::fs::create_dir_all(&out)).await
    };
    made.map_err(|error| vec![store_error(&error)])?;
    let mut merge = vec!["merge".into(), "-sparse".into()];
    merge.push(arguments(cx, &operation, counted.into_iter().map(PathBuf::into_os_string)).await?);
    merge.extend(["-o".into(), data.clone().into_os_string()]);
    if let Err(error) = ran(cx, (&profdata, merge), (&exec.root, false)).await {
        merged.diagnostics.push(error);
        return kept(cx, merged);
    }
    let mut profile = OsString::from("-instr-profile=");
    profile.push(&data);
    let mut instrumented = vec![profile];
    let objected = objects
        .into_iter()
        .flat_map(|object| [OsString::from("-object"), object.into_os_string()]);
    instrumented.push(arguments(cx, &operation, objected).await?);
    instrumented.push(format!("-ignore-filename-regex={FILTER}").into());
    for format in Coverage::ALL.into_iter().filter(|format| formats.contains(format)) {
        let path = out.join(format.file());
        let wrote = match format {
            Coverage::Lcov | Coverage::Json => {
                let kind = if format == Coverage::Lcov {
                    "-format=lcov"
                } else {
                    "-format=text"
                };
                let args = [&[OsString::from("export"), kind.into()][..], &instrumented[..]].concat();
                match ran(cx, (&llvm_cov, args), (&exec.root, true)).await {
                    Ok(result) => {
                        let bytes = written(cx, &result, &path).await?;
                        if format == Coverage::Lcov {
                            merged.counts = Some(counts(&bytes));
                        }
                        true
                    }
                    Err(error) => {
                        merged.diagnostics.push(error);
                        false
                    }
                }
            }
            Coverage::Html => {
                // On Unix, llvm-cov reads each `\` of its output directory as a separator. So it writes the report by a
                // path from its working directory, the root, to a new directory beside `html/`, which then replaces it.
                let fresh = out.join(format!(
                    ".html-{}",
                    operation.dir().file_name().unwrap_or_default().display()
                ));
                let mut args: Vec<OsString> = ["show", "-format=html", "-show-instantiations=false"]
                    .into_iter()
                    .chain([
                        "-show-line-counts-or-regions",
                        "-show-expansions",
                        "-show-branches=count",
                    ])
                    .chain(["-show-mcdc"])
                    .map(OsString::from)
                    .collect();
                let mut output = OsString::from("-output-dir=");
                output.push(fresh.strip_prefix(&exec.root).unwrap_or(&fresh));
                args.push(output);
                args.extend(instrumented.iter().cloned());
                let shown = ran(cx, (&llvm_cov, args), (&exec.root, false)).await;
                let (target, ok, out) = (path.clone(), shown.is_ok(), out.clone());
                let operations = operation.dir().parent().map(Path::to_path_buf).unwrap_or_default();
                let replace = move || -> std::io::Result<()> {
                    let gone = |dir: &Path| match std::fs::remove_dir_all(dir) {
                        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                        _ => Ok(()),
                    };
                    match ok {
                        true => gone(&target).and_then(|()| std::fs::rename(&fresh, &target))?,
                        false => gone(&fresh)?,
                    }
                    // The new directory of an operation that a kill ended goes with the next report.
                    for entry in std::fs::read_dir(&out)? {
                        let entry = entry?;
                        let name = entry.file_name();
                        let ended = (name.to_str().and_then(|name| name.strip_prefix(".html-")))
                            .is_some_and(|ended| !operations.join(ended).exists());
                        if ended {
                            gone(&entry.path())?;
                        }
                    }
                    Ok(())
                };
                (cx.runtime().blocking(0, replace).await).map_err(|error| vec![store_error(&error)])?;
                match shown {
                    Ok(_) => true,
                    Err(error) => {
                        merged.diagnostics.push(error);
                        false
                    }
                }
            }
        };
        if wrote {
            let shown = path.strip_prefix(&exec.root).unwrap_or(&path);
            merged.reports.push(slashed(shown));
        }
    }
    kept(cx, merged)
}

/// Gives `merged` to the `Report` of the operation.
fn kept(cx: &mut Cx<'_>, merged: Merged) -> Result<(), Failure> {
    report(cx, |report| {
        if let Some(tests) = &mut report.tests {
            tests.merged = Some(merged);
        }
    });
    Ok(())
}

/// The binary in the store of each instrumented run unit of `exec` and of each binary that its tests run
/// (`CARGO_BIN_EXE_<name>`). Each comes once, in plan order.
fn objects(exec: &Exec<'_>) -> Vec<PathBuf> {
    let units = exec.units;
    let instrumented = |unit: usize| units.codegen[units.units[unit].codegen.index()].coverage;
    let mut objects: Vec<PathBuf> = Vec::new();
    for &run_unit in &exec.tests {
        let RunUnit::Binary(unit) = run_unit else { continue };
        let started = std::iter::once(unit).chain(units.units[unit].exes().map(|bin| bin.index()));
        for unit in started.filter(|&unit| instrumented(unit)) {
            let Some(done) = exec.done.get(unit).and_then(Option::as_ref) else {
                continue;
            };
            let Some((name, _)) = done.artifacts.first() else {
                continue;
            };
            let path = exec.store.path(&format!("{}/{name}", done.dir));
            if !objects.contains(&path) {
                objects.push(path);
            }
        }
    }
    objects
}

/// The `llvm-<name>` of the component `llvm-tools` of `toolchain`, which `selection` selects. SR2005
/// for a toolchain that has none.
async fn tool(
    cx: &mut Cx<'_>,
    (selection, toolchain): (&Selection, &Toolchain),
    name: &str,
) -> Result<PathBuf, Failure> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let path = Path::new("lib/rustlib").join(&toolchain.host).join("bin").join(file);
    match toolchain::tool(cx, (selection, toolchain), ("llvm-tools", &toolchain.host, &path)).await? {
        Tool::Local(path) => Ok(path),
        Tool::Installed(component) => {
            let (_, view) = toolchain::paths(cx, toolchain, std::iter::empty(), &[component]).await?;
            Ok(view.join(path))
        }
    }
}

/// The argument `@<file>`: a response file in the private directory of `operation` that holds each of `args`, quoted, on
/// a line of its own. Each tool of LLVM reads it, so no command line grows with the number of binaries. A tool reads it
/// as the shell of its host splits words. On Unix a backslash escapes the next byte, so each `\` and `"` takes one.
/// No path of Windows holds a `"`.
async fn arguments(
    cx: &mut Cx<'_>,
    operation: &Operation,
    args: impl Iterator<Item = OsString>,
) -> Result<OsString, Failure> {
    let mut text = Vec::new();
    for arg in args {
        text.push(b'"');
        for &byte in arg.as_encoded_bytes() {
            if cfg!(unix) && matches!(byte, b'\\' | b'"') {
                text.push(b'\\');
            }
            text.push(byte);
        }
        text.extend_from_slice(b"\"\n");
    }
    let file = operation.file("rsp");
    let mut argument = OsString::from("@");
    argument.push(&file);
    let write = move || std::fs::write(&file, text);
    (cx.runtime().blocking(0, write).await).map_err(|error| vec![store_error(&error)])?;
    Ok(argument)
}

/// Runs `program` with `args` in `dir`, and keeps its standard output when `stdout` holds. SR5060 for a tool that does not
/// start or fails.
async fn ran(
    cx: &mut Cx<'_>,
    (program, args): (&Path, Vec<OsString>),
    (dir, stdout): (&Path, bool),
) -> Result<ProcessResult, Diagnostic> {
    let spec = ProcessSpec {
        stdout,
        ..ProcessSpec::new(program.to_path_buf(), args, Vec::new(), dir.to_path_buf())
    };
    let tool = program.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let failed = |reason: String| Diagnostic::error("SR5060", format!("the coverage tool `{tool}` failed: {reason}"));
    let runtime = cx.runtime();
    let token = (runtime.tokens().acquire().await).map_err(|error| failed(error.to_string()))?;
    let result = process::run(runtime, &spec, &token, std::future::pending(), |_| {})
        .await
        .map_err(|error| failed(format!("it did not start: {error}")))?;
    if result.status == Status::Exited(0) {
        return Ok(result);
    }
    let error = failed(result.status.ended(None));
    Err(match super::run::head(&result.stderr) {
        Some(head) => error.note(format!("its standard error begins:\n{head}")),
        None => error,
    })
}

/// Writes the standard output of `result` to `path` whole, and gives its bytes.
async fn written(cx: &mut Cx<'_>, result: &ProcessResult, path: &Path) -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    (result
        .stdout
        .reader()
        .and_then(|mut reader| reader.read_to_end(&mut bytes)))
    .map_err(|error| vec![store_error(&error)])?;
    let (dir, name) = (
        path.parent().unwrap_or(path).to_path_buf(),
        path.file_name().unwrap_or_default(),
    );
    let name = name.to_string_lossy().into_owned();
    cx.runtime()
        .blocking(bytes.len(), move || {
            crate::sys::fs::write_whole(&dir, &name, &bytes).map(|()| bytes)
        })
        .await
        .map_err(|error| vec![store_error(&error)])
}

/// The sums of the `LH`, `LF`, `FNH`, and `FNF` lines of an lcov report.
fn counts(lcov: &[u8]) -> Counts {
    let mut counts = Counts::default();
    for line in String::from_utf8_lossy(lcov).lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let Ok(value) = value.parse::<u64>() else { continue };
        let slot = match key {
            "LH" => &mut counts.lines[0],
            "LF" => &mut counts.lines[1],
            "FNH" => &mut counts.functions[0],
            "FNF" => &mut counts.functions[1],
            _ => continue,
        };
        *slot = slot.saturating_add(value);
    }
    counts
}
