//! The private structural check. Both output modes read the same ordered results.

use std::{collections::BTreeSet, fmt::Write as _, io::Write, path::Path};

use rsc_lint::clippy::{NEGATIVE_FEATURE_NAMES, REDUNDANT_FEATURE_NAMES};

use super::{
    EXIT_FAILED, EXIT_USAGE, Environment, Failed, Format, args::Parsed, fail, query, records, render::sanitize,
};
use crate::{
    diagnostic::Diagnostic,
    ops::{lint, query::execute},
    plan,
    project::lint::{
        Example,
        catalog::Catalog,
        compare::Comparison,
        krate::{Checked, Compared, Finding, Found},
    },
    sys::{fs::slashed, rt},
    toolchain::Mode,
};

fn example(parsed: &Parsed) -> Result<Option<Example>, Failed> {
    let invalid = |message| fail(Diagnostic::error("SR0004", message), EXIT_USAGE);
    let Some(rule) = parsed.value("example") else {
        if parsed.value("expect").is_some() {
            return Err(invalid("`--expect` requires `--example`"));
        }
        return Ok(None);
    };
    if parsed.args.is_empty() {
        return Err(invalid("`--example` requires a source file"));
    }
    let mut ranges = Vec::new();
    for text in parsed.values("expect") {
        let Some((start, end)) = text
            .split_once("..")
            .and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)))
            .filter(|(a, b)| a <= b)
        else {
            return Err(invalid("give a byte range such as `--expect 0..19`"));
        };
        ranges.push((start, end));
    }
    Ok(Some((rule.to_owned(), ranges)))
}

pub(super) async fn run(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = query::inputs(parsed)?;
    let file = parsed.args.first().map(String::as_str);
    let example = example(parsed)?;
    let checking = parsed.flag("check");
    let listed = parsed.flag("list") || parsed.value("compare").is_some();
    if checking && (file.is_some() || example.is_some() || listed) {
        return Err(fail(
            Diagnostic::error(
                "SR0004",
                "use `--check` without a file, `--list`, `--compare` or `--example`",
            ),
            EXIT_USAGE,
        ));
    }
    if parsed.value("compare").is_some() {
        if file.is_some() || example.is_some() || parsed.flag("list") {
            return Err(fail(
                Diagnostic::error("SR0004", "use `--compare` without a file, `--list` or `--example`"),
                EXIT_USAGE,
            ));
        }
        let mut rules = BTreeSet::new();
        for rule in parsed.values("compare") {
            if !matches!(rule, NEGATIVE_FEATURE_NAMES | REDUNDANT_FEATURE_NAMES) {
                return Err(fail(
                    Diagnostic::error("SR8101", format!("no native comparison for `{rule}`")),
                    EXIT_FAILED,
                ));
            }
            rules.insert(rule);
        }
        let operation = query::Operation::start("Comparing", format, environment, &inputs.counts);
        let answer = lint::compare(runtime, &inputs.request(), &rules).await;
        let ((reports, notices), _) = operation.answer(answer, (stdout, stderr))?;
        for notice in &notices {
            super::report(stderr, stdout, notice, format, environment);
        }
        for report in reports {
            let text = if format == Format::Json {
                records::lint_comparison(&report)
            } else {
                comparison(&report)
            };
            super::emit(stdout, text.as_bytes());
        }
        return Ok(());
    }
    if parsed.flag("list") {
        if file.is_some() || example.is_some() {
            return Err(fail(
                Diagnostic::error("SR0004", "use `--list` without a file or example"),
                EXIT_USAGE,
            ));
        }
        let operation = query::Operation::start("Listing", format, environment, &inputs.counts);
        let answer = lint::catalog(runtime, &inputs.request()).await;
        let ((packages, definitions), _) = operation.answer(answer, (stdout, stderr))?;
        let bytes: &[u8] = definitions.as_deref().map_or(&[], |bytes| bytes);
        let catalog = Catalog::read(bytes, &packages).map_err(|errors| (errors, EXIT_FAILED))?;
        for notice in &catalog.notices {
            super::report(stderr, stdout, notice, format, environment);
        }
        list(&catalog, format, stdout);
        return Ok(());
    }
    let proving = example.is_some();
    let operation = query::Operation::start("Linting", format, environment, &inputs.counts);
    let answer = lint::check(runtime, &inputs.request(), file, example).await;
    let result = operation.answer(answer, (stdout, stderr));
    if format == Format::Json && result.is_err() {
        super::emit(stdout, records::lint(file.unwrap_or("."), None).as_bytes());
    }
    let (reports, _) = result?;
    let mut failed = false;
    for report @ (dir, (revision, rules), files) in reports.iter() {
        let scope = file.unwrap_or_else(|| dir.to_str().filter(|s| !s.is_empty()).unwrap_or("."));
        if format == Format::Human {
            writeln!(
                stderr,
                "Checked `{}` · {} · {revision}",
                sanitize(scope),
                super::term::count(files.len(), "file")
            )
            .unwrap_or_default();
            for (name, level, _) in rules {
                writeln!(stderr, "  {level} {name}").unwrap_or_default();
            }
        }
        for (path, _, hits) in files {
            for (index, (start, end), expected) in hits {
                let Some((name, level, message)) = rules.get(*index) else {
                    return Err(fail(
                        Diagnostic::error("SR8102", "the result names an unknown rule"),
                        EXIT_FAILED,
                    ));
                };
                let denied = matches!(level.as_str(), "deny" | "forbid");
                failed |= denied;
                if format == Format::Json {
                    continue;
                }
                let message = format!("{name} at {}:{start}..{end} ({level}) {message}", slashed(path));
                let mut diagnostic = if denied {
                    Diagnostic::error("SR8103", message)
                } else {
                    Diagnostic::warning("SR8103", message)
                };
                if let Some(target) = expected {
                    diagnostic = diagnostic.note(format!("expected `{target}`"));
                }
                super::report(stderr, stdout, &diagnostic, format, environment);
            }
        }
        if format == Format::Json {
            super::emit(stdout, records::lint(scope, Some(report)).as_bytes());
        }
    }
    if !proving {
        let mut files = reports.iter().flat_map(|(_, _, files)| files);
        let selected = file.and_then(|_| files.next()).map(|(path, ..)| path.as_path());
        crates(
            runtime,
            (&inputs, selected, checking),
            (format, environment),
            (stdout, stderr),
        )
        .await?;
    }
    if failed { Err((Vec::new(), EXIT_FAILED)) } else { Ok(()) }
}

/// The provisional result of rsc for each crate of the last check, or of the check that `--check` runs first. Clippy
/// decides the project, so no finding here fails the command. A compile that did not reach its lints does.
async fn crates(
    runtime: &rt::Context,
    (inputs, selected, checking): (&query::Inputs, Option<&Path>, bool),
    (format, environment): (Format, Environment),
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let mut build = None;
    if checking {
        let request = plan::Request {
            project_defaults: true,
            ..plan::Request::default()
        };
        let operation = query::Operation::start("Checking", format, environment, &inputs.counts);
        let from = inputs.request();
        let answer = rt::boxed(|| execute(runtime, &from, (&request, None), Mode::Check, false, None)).await;
        build = Some(operation.answer(answer, (&mut *stdout, &mut *stderr))?.0);
    }
    let operation = query::Operation::start("Linting", format, environment, &inputs.counts);
    let answer = lint::crates(runtime, &inputs.request(), build.as_ref()).await;
    let (found, _) = operation.answer(answer, (&mut *stdout, &mut *stderr))?;
    let mut unreached = Vec::new();
    for (found, compared) in &found {
        let files: Vec<&Checked> = (found.report.files.iter())
            .filter(|file| selected.is_none_or(|path| file.path == path))
            .collect();
        if files.is_empty() {
            continue;
        }
        if format == Format::Json {
            super::emit(stdout, records::lint_crate(found, &files, compared.as_ref()).as_bytes());
        } else {
            stderr.push_str(&provisional(found, &files, compared.as_ref()));
        }
        if checking && compared.is_none() {
            let message = format!("the check did not reach the lints of `{}`", slashed(&found.source));
            unreached.push(Diagnostic::error("SR8102", message).help("run `sr check` and correct its errors"));
        }
    }
    if unreached.is_empty() {
        Ok(())
    } else {
        Err((unreached, EXIT_FAILED))
    }
}

/// One crate for a person. A comparison names only the findings on which rsc and the compiler differ.
fn provisional(found: &Found, files: &[&Checked], compared: Option<&Compared>) -> String {
    let mut lines = String::new();
    let mut line = |from: &str, path: &str, hit: &Finding| {
        let (start, end) = hit.range;
        let (path, message) = (sanitize(path), sanitize(&hit.message));
        writeln!(
            lines,
            "  {from}{} at {path}:{start}..{end} ({}) {message}",
            hit.rule, hit.level
        )
        .unwrap_or_default();
    };
    let summary = if let Some(compared) = compared {
        for (path, hit) in &compared.native {
            line("only rsc: ", path, hit);
        }
        for (path, hit) in &compared.compiler {
            line("only the compiler: ", path, hit);
        }
        let differ = compared.native.len() + compared.compiler.len();
        format!(
            "{} agree with the compiler, {differ} differ",
            super::term::count(compared.agreed, "finding")
        )
    } else {
        for file in files {
            for hit in &file.findings {
                line("", &slashed(&file.path), hit);
            }
        }
        super::term::count(
            files.iter().map(|file| file.findings.len()).sum(),
            "provisional finding",
        )
    };
    if let Some(cause) = &found.report.partial {
        writeln!(lines, "  incomplete: {}", sanitize(cause)).unwrap_or_default();
    }
    format!(
        "Crate `{}` · rsc · {summary}\n{lines}",
        sanitize(&slashed(&found.source))
    )
}

fn list(catalog: &Catalog<'_>, format: Format, stdout: &mut impl Write) {
    for scope in &catalog.scopes {
        let rows = catalog.rows(scope);
        if format == Format::Json {
            super::emit(stdout, records::lint_catalog(scope.name, rows).as_bytes());
            continue;
        }
        let mut text = format!(
            "{} · {} · project levels before source attributes\n",
            sanitize(scope.name),
            rsc_lint::catalog::CHANNEL
        );
        for row in rows {
            write!(
                text,
                "{}  {} (default {})  {}",
                row.entry.name, row.level, row.default, row.provider
            )
            .unwrap_or_default();
            if let Some((name, file)) = row.setting {
                write!(text, "  {name} in {}", sanitize(file)).unwrap_or_default();
            }
            for group in row.entry.groups {
                write!(text, "  {group}").unwrap_or_default();
            }
            for alias in row.entry.aliases() {
                write!(text, "  alias {alias}").unwrap_or_default();
            }
            writeln!(text, "  {}", sanitize(row.entry.description)).unwrap_or_default();
        }
        super::emit(stdout, text.as_bytes());
    }
}

fn comparison(report: &Comparison) -> String {
    let mut text = format!(
        "{} · {} · {}\nCandidate {} · project {} · effective {} · {}\n",
        sanitize(&report.scope),
        sanitize(&report.source),
        rsc_lint::catalog::CHANNEL,
        report.rule,
        report.project,
        report.effective,
        report.outcome,
    );
    if let Some((name, file)) = &report.setting {
        writeln!(text, "  Project setting {} in {}", sanitize(name), sanitize(file)).unwrap_or_default();
    }
    if let Some(range) = &report.directive {
        writeln!(text, "  Source setting at {}:{range:?}", sanitize(&report.source)).unwrap_or_default();
    }
    let (path, range) = &report.primary;
    for hit in report.findings.iter() {
        writeln!(text, "  {}:{range:?}  {}", sanitize(path), sanitize(&hit.message)).unwrap_or_default();
        writeln!(text, "  {}", sanitize(&hit.help)).unwrap_or_default();
        if let Some((file, key)) = &hit.manifest {
            writeln!(text, "  Manifest key at {}:{key:?}", sanitize(file)).unwrap_or_default();
        }
    }
    text
}
