//! Plans and runs for `sr build` and `sr check`, including `--plan`. Also handles `sr why
//! feature`. Renders human text or JSON Lines.

use std::{ffi::OsString, fmt::Write as _, io::Write, path::Path, process::Command, sync::Arc, time::Duration};

use super::{
    EXIT_FAILED, EXIT_USAGE, Environment, Failed, Format,
    args::Parsed,
    ci::Ci,
    fail,
    query::{Operation, inputs, target},
    records,
    term::{count, duration},
};
use crate::{
    diagnostic::{Diagnostic, and},
    digest::B3,
    exec::{
        Campaign, Case, Class, Coverage, Feed, Fresh, Fuzz, Harness, Merged, Minimized, Report, Run, Skipped, Tested,
        Tests, Verdict, Verified,
    },
    format::{
        events::{End, Kind},
        json::Writer,
    },
    model::{
        BitSet, Id, Interner,
        hash::{FastMap, FastSet},
    },
    ops::{
        edit,
        query::{self, Build, Named, Planned, Request},
        since::Selection,
    },
    plan::{self, Artifact, Cause, Input, Unit},
    project::{CrateKind, Selector},
    sys::{process::Status, rt},
    toolchain::{Arg, Mode, Sanitizer, Sink, Symbol, lower::Step},
};

/// Whether each command builds once, so no edit loop follows it: the variable `CI` is `true`, as the CI hosts set it.
/// Such a build takes no incremental slot (`plan::Request::once`). `sr ci` on a developer host keeps its slots, so
/// it reuses the results of `sr check` and `sr test` there.
fn builds_once() -> bool {
    std::env::var_os("CI").is_some_and(|value| value == "true")
}

/// The request of the command line. With no `--package`, a command that builds takes the member of its directory, else
/// the default members (`plan::Request::project_defaults`). `--workspace` takes each member, also with `--package`, and
/// `--release` is `--profile release`. A request of `Mode::Build` whose kinds take `lib` takes the library in each of its
/// kinds, as `cargo build --lib` does. SR0005 for both `--release` and `--profile`.
/// The request builds once while `CI` is `true` ([`builds_once`]).
pub(super) fn request(parsed: &Parsed, mode: Mode) -> Result<plan::Request, Failed> {
    let kinds: Vec<CrateKind> = parsed.values("kind").filter_map(CrateKind::parse).collect();
    let defaults = plan::Request::default();
    let profile = match (parsed.flag("release"), parsed.value("profile")) {
        (true, Some(_)) => {
            let diagnostic =
                Diagnostic::error("SR0005", "`--release` and `--profile` name two profiles").help("give one of them");
            return Err(fail(diagnostic, EXIT_USAGE));
        }
        (true, None) => Some("release"),
        (false, profile) => profile,
    };
    let packages = if parsed.flag("workspace") {
        Vec::new()
    } else {
        parsed.values("package").map(str::to_owned).collect()
    };
    let kinds = if kinds.is_empty() { defaults.kinds } else { kinds };
    let each_kind = mode == Mode::Build && kinds.contains(&CrateKind::Lib);
    let request = plan::Request {
        project_defaults: packages.is_empty()
            && !parsed.flag("workspace")
            && match parsed.commands.as_slice() {
                [command] => matches!(
                    command.name,
                    "build" | "check" | "test" | "run" | "bench" | "doc" | "fuzz"
                ),
                [why, feature] => why.name == "why" && feature.name == "feature",
                _ => false,
            },
        packages,
        kinds,
        each_kind,
        target: target(parsed)?.map(str::to_owned),
        profile: profile.map_or(defaults.profile, str::to_owned),
        features: plan::Listed::new(
            parsed
                .values("features")
                .flat_map(|list| list.split(','))
                .map(str::trim)
                .filter(|feature| !feature.is_empty())
                .map(str::to_owned)
                .collect(),
        ),
        all_features: parsed.flag("all-features"),
        default_features: !parsed.flag("no-default-features"),
        isolated: parsed.flag("isolated"),
        once: builds_once(),
        sanitizer: parsed
            .value("sanitize")
            .and_then(|kind| Sanitizer::ALL.into_iter().find(|sanitizer| sanitizer.as_str() == kind)),
        deps: parsed.flag("deps"),
        ..defaults
    };
    // `sr doc` documents the root crates of the request.
    Ok(
        match parsed.commands.last().is_some_and(|command| command.name == "doc") {
            true => request.documented(!parsed.flag("no-deps"), parsed.flag("document-private-items")),
            false => request,
        },
    )
}

/// The plan of the request on the command line, with its warnings reported.
async fn planned(
    runtime: &rt::Context,
    parsed: &Parsed,
    (mode, wanted): (Mode, &plan::Request),
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<Planned, Failed> {
    let inputs = inputs(parsed)?;
    let request = Request {
        locked: parsed.flag("locked"),
        ..inputs.request()
    };
    let operation = Operation::start("Planning", format, environment, &inputs.counts);
    let answer = query::plan_since(runtime, &request, (wanted, parsed.value("since")), mode).await;
    let elapsed = operation.end();
    for warning in answer
        .warnings
        .iter()
        .chain(answer.result.as_ref().ok().and_then(|planned| planned.ignored.as_ref()))
        .chain(answer.result.iter().flat_map(|planned| &planned.warnings))
    {
        super::report(stderr, stdout, warning, format, environment);
    }
    // The moves of a lock that the run wrote come first, also when the plan fails.
    super::lock::report(&answer.resolved, false, format, environment, (stdout, stderr));
    let planned = answer.result.map_err(|errors| (errors, EXIT_FAILED))?;
    if parsed.flag("plan") {
        planned.check_linkers().map_err(|errors| (errors, EXIT_FAILED))?;
    }
    if let Some(selection) = &planned.selection {
        selected(selection, format, (stdout, stderr));
    }
    if format == Format::Human {
        writeln!(
            stderr,
            "Finished plan in {} · {}, {}",
            duration(elapsed),
            count(planned.units.units.len(), "unit"),
            count(planned.actions.len(), "action")
        )
        .unwrap_or_default();
    }
    Ok(planned)
}

/// `sr build` and `sr check`: with `--plan`, the plan of the request. Without it, the run of the plan. `sr check
/// --all-contexts` takes each feature context instead, and `sr check --msrv` each MSRV context (see [`contexts`]).
pub(super) async fn plan(
    runtime: &rt::Context,
    parsed: &Parsed,
    mode: Mode,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    candidate(parsed, false)?;
    let planning = parsed.flag("plan");
    if (parsed.options.iter()).any(|(opt, _)| matches!(opt.long, "all-contexts" | "msrv")) {
        let set = match parsed.flag("msrv") {
            true => Set::Msrv,
            false => Set::Policy,
        };
        return contexts(runtime, (parsed, None), set, format, environment, (stdout, stderr)).await;
    }
    let mut wanted = self::request(parsed, mode)?;
    let universal = wanted.target.as_deref() == Some(crate::exec::UNIVERSAL);
    if universal && parsed.flag("edits") {
        return Err(fail(
            Diagnostic::error("SR0005", "verify candidate edits on each Mac architecture separately"),
            EXIT_USAGE,
        ));
    }
    let mut slices = Vec::new();
    let targets = if universal { &crate::exec::SLICES[..] } else { &[""] };
    for target in targets {
        if universal {
            wanted.target = Some((*target).to_owned());
        }
        if planning {
            let planned = planned(runtime, parsed, (mode, &wanted), format, environment, (stdout, stderr)).await?;
            // A closed output ends the results. It is not a failure.
            let _closed = print(stdout, &planned, parsed.flag("explain"), format);
        } else {
            let slice = std::cell::Cell::new(Vec::new());
            let what = (mode, wanted.clone(), After::Nothing(universal.then_some(&slice)));
            build(runtime, (parsed, None), what, format, environment, (stdout, stderr)).await?;
            if universal {
                slices.push(slice.into_inner());
            }
        }
    }
    if universal && !planning && mode == Mode::Build {
        let combined = runtime
            .blocking(0, move || crate::exec::universal(slices))
            .await
            .map_err(|error| {
                fail(
                    Diagnostic::error("SR4031", format!("cannot assemble universal2: {error}")),
                    EXIT_FAILED,
                )
            })?;
        for (item, path) in combined {
            if format == Format::Json {
                super::emit(stdout, records::artifact(&item, &path).as_bytes());
            } else {
                writeln!(stderr, "Built {}", path.display()).unwrap_or_default();
            }
        }
    }
    Ok(())
}

/// The checks of the obligation `check` or `doc` of `sr ci`: each of `requests`, also after one that failed. Gives the
/// errors of them all.
pub(super) async fn required(
    runtime: &rt::Context,
    (parsed, ci): (&Parsed, &Ci),
    requests: Vec<plan::Request>,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let (mut failed, mut errors) = (false, Vec::new());
    for mut wanted in requests {
        if let Some(assigned) = ci.assigned(obligation(&wanted, false), None) {
            // A check has separate requests for ordinary crates and fuzz targets.
            // A root of the other request must not enter the key of this selection.
            let fuzz = wanted.kinds.contains(&CrateKind::Fuzz);
            let selected: Vec<_> = assigned
                .filter(|unit| (unit.kind == CrateKind::Fuzz.as_str()) == fuzz)
                .map(|unit| unit.id)
                .collect();
            if selected.is_empty() {
                continue;
            }
            wanted.selected = Some(plan::Kept::new(selected));
        }
        let what = (Mode::Check, wanted, After::Nothing(None));
        let ci = Some((ci, None));
        if let Err((found, _)) = build(runtime, (parsed, ci), what, format, environment, (stdout, stderr)).await {
            failed = true;
            // An error of the project stops each request, and it reports once.
            for error in found {
                if !errors.contains(&error) {
                    errors.push(error);
                }
            }
        }
    }
    match failed {
        true => Err((errors, EXIT_FAILED)),
        false => Ok(()),
    }
}

/// Writes the units and actions of `planned`, for people or as JSON Lines.
fn print(stdout: &mut impl Write, planned: &Planned, explain: bool, format: Format) -> std::io::Result<()> {
    let names = planned.names.read();
    let roots = planned.units.root_set();
    match format {
        Format::Human => human(stdout, planned, &names, &roots, explain),
        Format::Json => json(stdout, planned, &names, &roots),
    }
}

/// `sr check --all-contexts`: the plan or the check of each feature context of the selected packages, in
/// one session. The report of a context ends before the next context starts. A failed context keeps the results of the
/// others, and a note on each of its errors names it. A failed isolated context also names each feature that only its
/// unified context borrows. `--fail-fast` also stops the later contexts. Then the check of each package gives the
/// unused-dependency invariant: SR4017 and SR4016, and the rows of cfgs and visibility: SR4023 and SR4024.
/// Each unused private feature is SR4019.
/// `sr check --msrv` takes the MSRV context of each feature context of each package that states `rust-version`
/// instead, and the check `targets` of `sr ci` the contexts of each target, both with no invariant. With `--since`, one
/// comparison selects the units of each context.
/// `sr fix` writes the fixes of the policy contexts first, and the check is then the repeated required check.
/// SR0004 for an option that selects features or crate kinds. SR0005 for both sets of contexts.
/// For people, each context gives its line and the summary line of its check. In `sr ci`, the contexts give one summary
/// line, as each other required check does.
pub(super) async fn contexts(
    runtime: &rt::Context,
    (parsed, ci): (&Parsed, Option<&Ci>),
    set: Set,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let minimum = set == Set::Msrv;
    if minimum && parsed.flag("all-contexts") {
        let error = Diagnostic::error("SR0005", "`--all-contexts` and `--msrv` name two sets of contexts")
            .help("give one of them");
        return Err(fail(error, EXIT_USAGE));
    }
    let option = if minimum { "msrv" } else { "all-contexts" };
    let features = ["features", "all-features", "no-default-features", "isolated", "kind"];
    if let Some(long) = features.into_iter().find(|long| parsed.flag(long)) {
        let kinds = if minimum {
            "the crates that users build"
        } else {
            "each crate kind"
        };
        let error = Diagnostic::error("SR0004", format!("`--{long}` does not apply to `--{option}`")).help(format!(
            "the feature policy of each package selects its contexts, and each context takes {kinds}"
        ));
        return Err(fail(error, EXIT_USAGE));
    }
    // A context keeps only the profile and the target of the request, so it would drop the sanitizer.
    if parsed.flag("sanitize") {
        let error = Diagnostic::error("SR0004", format!("`--sanitize` does not apply to `--{option}`"))
            .help("each context builds with the toolchain of its own role, so give `--sanitize` to a run of one");
        return Err(fail(error, EXIT_USAGE));
    }
    let inputs = inputs(parsed)?;
    let wanted = self::request(parsed, Mode::Check)?;
    let request = Request {
        locked: parsed.flag("locked"),
        held: ci.map(|ci| &ci.held),
        ..inputs.request()
    };
    let (planning, fail_fast) = (parsed.flag("plan"), parsed.flag("fail-fast"));
    let (derive, obligation): (query::Derive, _) = match set {
        Set::Policy | Set::Fix => (plan::contexts, "features"),
        Set::Targets => (plan::targets, "targets"),
        Set::Msrv => (plan::minimums, "msrv"),
    };
    let mut contexts = match query::contexts(runtime, &request, (&wanted, derive), !planning).await {
        Ok(contexts) => contexts,
        Err(answer) => {
            super::reports(&answer.warnings, format, environment, (stdout, stderr));
            super::lock::report(&answer.resolved, false, format, environment, (stdout, stderr));
            return Err((answer.result.err().unwrap_or_default(), EXIT_FAILED));
        }
    };
    let mut failed = false;
    if set == Set::Fix {
        let operation = Operation::start("Fixing", format, environment, &inputs.counts);
        let fixed = edit::fix(runtime, &request, &mut contexts, &wanted, parsed.flag("baseline")).await;
        let elapsed = operation.end();
        failed = fixes(&fixed, elapsed, (format, environment), (stdout, stderr));
    }
    // Each diagnostic that the report holds, so each one reports once: each context gives the warnings of the project
    // again. An error of a context stays without the note that names the context, so a later check reports only the
    // failures of the contexts that the loop did not run.
    let mut reported: Vec<Diagnostic> = Vec::new();
    // Each diagnostic of rustc that an earlier context gave: each context compiles or reuses the crates of the project
    // again, and each gives their diagnostics again.
    let mut given: FastSet<B3> = FastSet::default();
    let (started, mut counted) = (std::time::Instant::now(), 0);
    for at in 0..contexts.contexts.len() {
        // A shard of `sr ci` checks only the roots of its items, in the contexts that hold them.
        if let Some(selected) = ci.and_then(|ci| ci.selected(obligation, Some(&contexts.contexts[at]))) {
            if selected.is_empty() {
                continue;
            }
            contexts.contexts[at].request.selected = Some(plan::Kept::new(selected));
        }
        let context = &contexts.contexts[at];
        let label = context.label();
        // Each target of `sr ci` has a command of its own, which names the package, its features, and the target.
        let again = ci.map(|_| {
            let named = super::ci::within(parsed, (set == Set::Targets).then_some(context));
            rebuild(obligation, &context.request, &named)
        });
        match format {
            Format::Json => super::emit(stdout, records::context(context).as_bytes()),
            Format::Human if planning => super::emit_line(stdout, format_args!("{label}")),
            Format::Human if ci.is_some() => {}
            Format::Human => writeln!(stderr, "Context {label}").unwrap_or_default(),
        }
        let result = if planning {
            match contexts.plan_since(runtime, &request, at, parsed.value("since")).await {
                Ok(planned) => {
                    if let Some(selection) = &planned.selection {
                        selected(selection, format, (stdout, stderr));
                    }
                    let warnings = planned.ignored.iter();
                    once(&mut reported, warnings, (format, environment), (stdout, stderr));
                    drop(print(stdout, &planned, parsed.flag("explain"), format));
                    Ok(())
                }
                Err(errors) => Err(errors),
            }
        } else {
            // The event records of JSON mode follow what stdout already holds. People get the diagnostics of a context
            // after its check, so each one follows the line that names its context.
            drop(stdout.flush());
            let (operation, feed) = match format {
                Format::Human => (Operation::start("Checking", format, environment, &inputs.counts), None),
                Format::Json => Operation::build("Checking", format, environment, &inputs.counts),
            };
            let streamed = feed.is_some();
            // People get the text after the check, and GitHub annotations name each file below the root that the header
            // of a feed gives. No thread reads that feed.
            let feed = feed.or_else(|| environment.github.map(|_| Arc::new(Feed::new(true))));
            let checked = contexts
                .check(runtime, &request, (at, parsed.value("since")), (fail_fast, feed))
                .await;
            let elapsed = operation.end();
            match checked {
                Ok(mut run) => {
                    if let Some(ci) = ci {
                        ci.cover(obligation, Some(&contexts.contexts[at]), &run);
                    }
                    (run.report.rendered).retain(|one| given.insert(one.identity()));
                    once(&mut reported, &run.warnings, (format, environment), (stdout, stderr));
                    if let Some(selection) = &run.selection {
                        selected(selection, format, (stdout, stderr));
                        if let Some(github) = environment.github {
                            github.selection(selection);
                        }
                    }
                    counted += 1;
                    let shown = (elapsed, streamed, ci.is_none().then_some("check"));
                    finished(
                        run,
                        (&wanted.profile, &Default::default(), again.as_deref()),
                        shown,
                        format,
                        environment,
                        (stdout, stderr),
                    )
                    .map_err(|(errors, _)| errors)
                }
                Err(errors) => Err(errors),
            }
        };
        if let Err(mut errors) = result {
            failed = true;
            // A feature that only the unified context gives explains an isolated failure.
            let borrowed = contexts.borrowed(runtime, at).await;
            errors.dedup();
            for error in errors {
                let mut noted = error.clone().note(format!("in context `{label}`"));
                for note in &borrowed {
                    noted = noted.note(note);
                }
                super::report(stderr, stdout, &noted, format, environment);
                if !reported.contains(&error) {
                    reported.push(error);
                }
            }
            if fail_fast {
                break;
            }
        }
    }
    if !planning && obligation == "features" {
        let mut invariants: Vec<Diagnostic> = match contexts.invariants(runtime).await {
            // One compile that left no result gives one SR4016 for each package that it leaves unverified.
            Ok(answers) => (answers.iter())
                .flat_map(|(checked, rows)| {
                    let rows = rows.iter().flat_map(crate::evidence::rows::Row::diagnostics);
                    checked.diagnostics(true).into_iter().chain(rows)
                })
                .chain(crate::evidence::unused::unbuilt(
                    answers.iter().map(|(checked, _)| checked),
                ))
                .collect(),
            Err(errors) => errors,
        };
        invariants.extend(match contexts.features(runtime).await {
            Ok(features) => features.unused.iter().map(plan::unused_feature).collect(),
            Err(errors) => errors,
        });
        failed |= (invariants.iter()).any(|diagnostic| diagnostic.severity == crate::diagnostic::Severity::Error);
        once(&mut reported, &invariants, (format, environment), (stdout, stderr));
    }
    let answer = contexts.close(runtime, &request).await;
    super::reports(&answer.warnings, format, environment, (stdout, stderr));
    super::lock::report(&answer.resolved, false, format, environment, (stdout, stderr));
    match answer.result {
        Err(errors) => Err((errors, EXIT_FAILED)),
        // Each error of a failed context has its report.
        Ok(()) if failed => Err((Vec::new(), EXIT_FAILED)),
        Ok(()) => {
            if ci.is_some() && format == Format::Human && !planning {
                let contexts = count(counted, "context");
                super::term::outcome(stderr, obligation, "passed", started.elapsed(), &contexts);
            }
            Ok(())
        }
    }
}

/// The contexts of a required check: the policy contexts of `sr check --all-contexts`, the contexts of each target of
/// the project in `sr ci`, the MSRV contexts of `sr check --msrv`, or the policy contexts after the fixes of `sr fix`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Set {
    Policy,
    Targets,
    Msrv,
    Fix,
}

/// Writes each round of `fixed`: for people, one line for each fix, else one `fix` record for each round.
/// Then each diagnostic of the rounds, and for people one summary line. Gives whether a diagnostic is an error.
fn fixes(
    fixed: &edit::Fixed,
    elapsed: Duration,
    (format, environment): (Format, Environment),
    (stdout, stderr): (&mut impl Write, &mut String),
) -> bool {
    for (at, round) in fixed.rounds.iter().enumerate() {
        match format {
            Format::Human => {
                let undone = if round.kept { "" } else { ", rolled back" };
                for (code, file, change) in &round.fixes {
                    super::emit_line(stdout, format_args!("{file}: {change} ({code}{undone})"));
                }
            }
            Format::Json => super::emit(stdout, records::fix(at + 1, round).as_bytes()),
        }
    }
    for diagnostic in &fixed.diagnostics {
        super::report(stderr, stdout, diagnostic, format, environment);
    }
    if format == Format::Human {
        let kept: Vec<&edit::Round> = fixed.rounds.iter().filter(|round| round.kept).collect();
        let changes = kept.iter().map(|round| round.fixes.len()).sum();
        let mut files: Vec<&str> = (kept.iter())
            .flat_map(|round| round.edits.iter().map(|edit| edit.0.as_str()))
            .collect();
        files.sort_unstable();
        files.dedup();
        writeln!(
            stderr,
            "Finished fix in {} · {} in {}, {}",
            duration(elapsed),
            count(changes, "change"),
            count(files.len(), "file"),
            count(kept.len(), "round")
        )
        .unwrap_or_default();
    }
    (fixed.diagnostics.iter()).any(|diagnostic| diagnostic.severity == crate::diagnostic::Severity::Error)
}

/// Reports each of `diagnostics` that `reported` does not hold yet, and keeps it there.
fn once<'d>(
    reported: &mut Vec<Diagnostic>,
    diagnostics: impl IntoIterator<Item = &'d Diagnostic>,
    (format, environment): (Format, Environment),
    (stdout, stderr): (&mut impl Write, &mut String),
) {
    for diagnostic in diagnostics {
        if !reported.contains(diagnostic) {
            super::report(stderr, stdout, diagnostic, format, environment);
            reported.push(diagnostic.clone());
        }
    }
}

/// `sr run`: builds the named binary, then runs it with the arguments after `--`. The program gets
/// Cargo's run variables beside those of subrosa. The runner of its target starts it, as `cargo run` starts it.
pub(super) async fn run(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<super::Program, Failed> {
    let tool = parsed
        .args
        .first()
        .filter(|_| parsed.commands.first().is_some_and(|command| command.name == "tool"));
    let root = if let Some(selector) = tool {
        super::tools::disposable(runtime, parsed, selector).await?
    } else {
        None
    };
    let Executable {
        run: program, guard, ..
    } = executable(
        runtime,
        parsed,
        (tool.map(String::as_str), root.as_deref()),
        format,
        environment,
        (stdout, stderr),
    )
    .await?;
    // The first argument of the program is its path below the working directory, as `cargo run` gives it. The path of
    // the program is real, so the base is the real path of the directory: a Windows directory can have a short name. A
    // bare name takes `./`, so no search of `PATH` finds another program.
    let dir = (std::env::current_dir())
        .and_then(|dir| crate::sys::fs::real(&dir))
        .unwrap_or_default();
    let path = match program.path.strip_prefix(dir) {
        Ok(path) if path.parent() == Some(Path::new("")) => Path::new(".").join(path),
        Ok(path) => path.to_path_buf(),
        Err(_) => program.path.clone(),
    };
    // The runner of its target, when it has one, starts it: the arguments of the runner, then that path, then the
    // arguments after `--`, as in Cargo (`Compilation::target_process`).
    let mut command = match &program.runner {
        Some((runner, args)) => {
            let mut command = Command::new(crate::sys::process::found(runner).as_ref().unwrap_or(runner));
            command.args(args).arg(path);
            command
        }
        None => Command::new(path),
    };
    command
        .args(&parsed.rest)
        .envs(program.vars(|name| std::env::var_os(name)));
    #[cfg(unix)]
    crate::sys::process::direct(&mut command, None, std::env::vars_os());
    Ok(super::Program { command, guard })
}

pub(super) struct Executable {
    pub(super) run: Run,
    pub(super) artifact: Option<(String, B3, String)>,
    pub(super) guard: Option<crate::sys::fs::Lock>,
}

/// Builds the selected binary. A project tool always builds for the host in the release profile.
pub(super) async fn executable(
    runtime: &rt::Context,
    parsed: &Parsed,
    (tool, root): (Option<&str>, Option<&Path>),
    format: Format,
    environment: Environment,
    out: (&mut impl Write, &mut String),
) -> Result<Executable, Failed> {
    let named = Named {
        bin: parsed.value("bin").map(str::to_owned),
        example: parsed.value("example").map(str::to_owned),
    };
    let mut plan = self::request(parsed, Mode::Build)?;
    if let Some(tool) = tool {
        plan.tool = Some(tool.to_owned());
        plan.profile = "release".to_owned();
        plan.isolated = true;
        plan.once = true;
    }
    build(
        runtime,
        (parsed, None),
        (Mode::Build, plan, After::Program(&named, root)),
        format,
        environment,
        out,
    )
    .await?
    .ok_or_else(|| {
        fail(
            Diagnostic::error("SR4006", "the selected package produced no executable"),
            EXIT_FAILED,
        )
    })
}

/// `sr test` and `sr bench`. `sr test` builds the tests and the examples of the request in the `test`
/// profile, as `cargo test` does, and runs each test and the doctests of each library with the arguments after `--`. The output of each failed run
/// prints first, then one summary line. `sr bench` builds the benches in the `bench` profile and runs each one alone
/// after the build with `--bench`, and the output of each run prints. SR5017 when a run failed. `sr test --no-run`
/// builds the tests and runs none, as `cargo test --no-run` does: a doctest compiles only when it runs, so none builds.
/// `sr ci` gives its session, and for the tests of one context, that context, whose features `parsed` holds.
pub(super) async fn test(
    runtime: &rt::Context,
    (parsed, ci): (&Parsed, Option<(&Ci, Option<&plan::Context>)>),
    class: Class,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    candidate(parsed, !parsed.flag("no-run"))?;
    unrun(parsed)?;
    let mut wanted = tests(parsed, class)?;
    wanted.selected = ci
        .and_then(|(ci, context)| ci.selected(obligation(&wanted, true), context))
        .map(plan::Kept::new);
    if let (Some((_, Some(context))), Format::Json) = (ci, format) {
        super::emit(stdout, records::context(context).as_bytes());
    }
    let what = (Mode::Build, wanted, After::Tests(class));
    build(runtime, (parsed, ci), what, format, environment, (stdout, stderr))
        .await
        .map(drop)
}

/// SR0005 for `--no-run` with an option that only a run of the tests takes.
fn unrun(parsed: &Parsed) -> Result<(), Failed> {
    let ran = [
        "no-capture",
        "junit",
        "failed",
        "seed",
        "unset-env",
        "fixture",
        "bless",
        "coverage",
    ];
    match ran.into_iter().find(|long| parsed.flag("no-run") && parsed.flag(long)) {
        Some(long) => {
            let error = Diagnostic::error(
                "SR0005",
                format!("`--no-run` runs no test, and `--{long}` works on a run"),
            )
            .help("give one of them");
            Err(fail(error, EXIT_USAGE))
        }
        None => Ok(()),
    }
}

/// The build of the tests of `sr test --bundle`, in the session of `ci`: the request of `sr
/// test` with the roots `roots` selected, the units of the items of its plan. It runs no test: it gives the record of
/// each run unit.
pub(super) async fn bundle(
    runtime: &rt::Context,
    (parsed, ci): (&Parsed, &Ci),
    roots: Vec<crate::digest::B3>,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<crate::exec::Bundle, Failed> {
    let mut wanted = tests(parsed, Class::Shared)?;
    wanted.selected = Some(plan::Kept::new(roots));
    let held = std::cell::Cell::new(None);
    let what = (Mode::Build, wanted, After::Bundle(&held));
    let ci = Some((ci, None));
    build(runtime, (parsed, ci), what, format, environment, (stdout, stderr)).await?;
    Ok(held.take().unwrap_or_default())
}

/// The run of the run units of the bundle `file` of `sr test --run-bundle`, which `bundle` holds, in the session of
/// `ci`: no compile, and the output of `sr test`.
pub(super) async fn unbundled(
    runtime: &rt::Context,
    (parsed, ci): (&Parsed, &Ci),
    bundled: &crate::exec::Runnable,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let mut wanted = tests(parsed, Class::Shared)?;
    wanted.profile.clone_from(&bundled.bundle.profile);
    let what = (Mode::Build, wanted, After::Unbundle(bundled));
    let ci = Some((ci, None));
    build(runtime, (parsed, ci), what, format, environment, (stdout, stderr))
        .await
        .map(drop)
}

/// `sr fuzz`: builds each fuzz crate of the root packages that the words name, or each one, in the profile
/// `fuzz` with the sanitizer `address`. Then it runs a campaign of each one (Campaigns), the one input of `--input` in
/// the one crate that it names (One input), or with `--minimize` a merge of the corpora of each one (Minimization). The
/// runs go at once, each on one token. SR5017 when a run failed.
pub(super) async fn fuzz(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let fuzz = budget(parsed)?;
    let mut wanted = self::request(parsed, Mode::Build)?;
    wanted.kinds = vec![CrateKind::Fuzz];
    wanted.crates.clone_from(&parsed.args);
    if !parsed.flag("profile") {
        "fuzz".clone_into(&mut wanted.profile);
    }
    wanted.sanitizer = wanted.sanitizer.or(Some(Sanitizer::Address));
    let what = (Mode::Build, wanted, After::Fuzz(&fuzz));
    build(runtime, (parsed, None), what, format, environment, (stdout, stderr))
        .await
        .map(drop)
}

/// What `sr fuzz` runs of each fuzz crate. With `--minimize`, a merge of each corpus, which takes no budget,
/// seed, or input, else SR0004 (Minimization). With `--input`, the one file, as an absolute path, because the
/// process runs in the package (One input). SR0004 for a path that names no regular file: libFuzzer reads a directory as
/// a corpus, and fuzzes it with no limit. SR0004 also for no crate name, two names, a budget, or a seed. Else the
/// budget of each campaign (Campaigns): `--runs` with the seed of `--seed`, 1 when none, or `--seconds` with the seed
/// of `--seed`. SR0006 with no budget. SR0004 for both budgets, and for a value outside the range that libFuzzer reads
/// as written: it holds `-runs` and `-max_total_time` as an `int`, and `-seed` as an `unsigned int` (probe of
/// 2026-11-11). It reads `-max_total_time=0` as no limit, and `-seed=0` as its own choice of a seed.
fn budget(parsed: &Parsed) -> Result<Fuzz, Failed> {
    if parsed.flag("minimize") {
        if let Some(long) = ["runs", "seconds", "seed", "input"]
            .into_iter()
            .find(|long| parsed.flag(long))
        {
            let message = format!("`--minimize` merges each corpus, and `--{long}` is an option of another run");
            return Err(fail(
                Diagnostic::error("SR0004", message).help("give one of them"),
                EXIT_USAGE,
            ));
        }
        return Ok(Fuzz::Minimize);
    }
    let input = parsed.value("input");
    if let Some(file) = input {
        let refused = |message: String, help: &str| {
            let error = Diagnostic::error("SR0004", message).help(help);
            Err(fail(error, EXIT_USAGE))
        };
        let budgeted = ["runs", "seconds", "seed"].into_iter().find(|long| parsed.flag(long));
        if let Some(long) = budgeted {
            let message = format!("`--input` runs one input, and `--{long}` is an option of a campaign");
            return refused(message, "give one of them");
        }
        // A campaign takes a repeated name once, so one input does too.
        let mut names: Vec<&String> = parsed.args.iter().collect();
        names.sort_unstable();
        names.dedup();
        if names.len() != 1 {
            let named = match names.len() {
                0 => "none".to_owned(),
                more => more.to_string(),
            };
            let message = format!("`--input` needs one fuzz crate, and the command names {named}");
            let help = "name the fuzz crate of the input, as in `sr fuzz <crate> --input <file>`";
            return refused(message, help);
        }
        let path = std::path::absolute(file).unwrap_or_else(|_| file.into());
        let what = match std::fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() => return Ok(Fuzz::Input(path)),
            Ok(metadata) if metadata.is_dir() => "is a directory",
            Ok(_) => "is no regular file",
            Err(_) => "does not exist",
        };
        let message = format!(
            "`{file}` is not a valid value for `--input`: `{}` {what}",
            path.display()
        );
        return refused(message, "give the path of one file, such as a blob that SR5062 names");
    }
    let int = u64::from(i32::MAX.unsigned_abs());
    let count = |long: &str, (least, most): (u64, u64), help: &str| -> Result<Option<u64>, Failed> {
        let Some(value) = parsed.value(long) else {
            return Ok(None);
        };
        match value.parse() {
            Ok(count) if (least..=most).contains(&count) => Ok(Some(count)),
            _ => {
                let error = Diagnostic::error("SR0004", format!("`{value}` is not a valid value for `--{long}`"))
                    .help(format!("give a value from {least} to {most}: {help}"));
                Err(fail(error, EXIT_USAGE))
            }
        }
    };
    let seed = count(
        "seed",
        (1, u64::from(u32::MAX)),
        "libFuzzer reads 0 as its own choice of a seed",
    )?;
    let runs = count("runs", (0, int), "libFuzzer reads a larger value as another count");
    let seconds = count("seconds", (1, int), "libFuzzer reads 0 as no limit");
    match (runs?, seconds?) {
        (Some(runs), None) => Ok(Fuzz::Runs {
            runs,
            seed: seed.unwrap_or(1),
        }),
        (None, Some(seconds)) => Ok(Fuzz::Seconds { seconds, seed }),
        (Some(_), Some(_)) => {
            let error =
                Diagnostic::error("SR0004", "`--runs` and `--seconds` give two budgets").help("give one of them");
            Err(fail(error, EXIT_USAGE))
        }
        (None, None) => {
            let error = Diagnostic::error("SR0006", "a campaign needs a budget")
                .help("give `--runs <count>`, or `--seconds <count>`, or run one input with `--input <file>`");
            Err(fail(error, EXIT_USAGE))
        }
    }
}

/// The words of each option of `parsed` that changes the binary of a test or a campaign, with each value quoted for the
/// shell of the host: `--profile`, `--release`, `--features`, `--all-features`, `--no-default-features`, `--target`, and
/// `--sanitize`. Keep each `--fixture` too, so the command of SR5077 runs with the same programs. Then each word
/// after `--`, quoted, which the command of SR5077 gives again, so the harness runs the case as it did.
fn rebuilt(parsed: &Parsed) -> [Vec<String>; 2] {
    let binary = [
        "profile",
        "release",
        "features",
        "all-features",
        "no-default-features",
        "target",
        "sanitize",
        "fixture",
    ];
    let quote = crate::format::response::quote_shell;
    let options = (parsed.options.iter())
        .filter(|(opt, _)| binary.contains(&opt.long))
        .map(|(opt, value)| match value {
            Some(value) => format!("--{} {}", opt.long, quote(value)),
            None => format!("--{}", opt.long),
        });
    let rest = parsed.rest.iter().map(|word| quote(&word.to_string_lossy()));
    [options.collect(), rest.collect()]
}

/// The request of `sr test` (`Class::Shared`) or of `sr bench` on the command line: its tests and examples in the `test`
/// profile, with the doctests of each library, or its benches in the `bench` profile. A profile on the command line
/// stays.
pub(super) fn tests(parsed: &Parsed, class: Class) -> Result<plan::Request, Failed> {
    let mut wanted = self::request(parsed, Mode::Build)?;
    let (mut kinds, profile) = match class {
        Class::Shared => (vec![CrateKind::Test, CrateKind::Example], "test"),
        Class::Exclusive => (vec![CrateKind::Bench], "bench"),
    };
    // The fuzz crates replay their corpora only when a word takes their kind, as `cargo test` builds no fuzz crate.
    if class == Class::Shared && selector(parsed)?.is_some_and(|selector| selector.takes_kind(CrateKind::Fuzz)) {
        kinds.push(CrateKind::Fuzz);
    }
    let coverage = parsed.flag("coverage");
    wanted.kinds = kinds;
    wanted.tests = class == Class::Shared;
    if !parsed
        .options
        .iter()
        .any(|(opt, _)| matches!(opt.long, "profile" | "release"))
    {
        wanted.profile = if coverage { "coverage" } else { profile }.to_owned();
    }
    Ok(wanted)
}

/// The selector of the words of `sr test` before `--`, or `None` with no word. SR0004 for
/// words that are no terms.
pub(super) fn selector(parsed: &Parsed) -> Result<Option<Selector>, Failed> {
    if parsed.args.is_empty() {
        return Ok(None);
    }
    let words = parsed.args.join(" ");
    Selector::parse(&words).map(Some).map_err(|why| {
        let message = format!("`{words}` is no selector of tests: {why}");
        let help = "write terms such as `package:app`, `crate:main`, `kind:doctest`, `test:parse*`, `!test:slow*`, or \
                    a part of the name of a test";
        fail(Diagnostic::error("SR0004", message).help(help), EXIT_USAGE)
    })
}

/// The command that compiles again what the build `wanted` of the obligation `obligation` of `sr ci` compiled: the
/// command of the obligation for each package of `parsed`, or for each member, with `--no-run` for a run of tests, and the
/// options of `parsed` that change its build. The help of SR5003 gives it.
fn rebuild(obligation: &str, wanted: &plan::Request, parsed: &Parsed) -> String {
    let kinds = || {
        let kinds = wanted.kinds.iter().map(|kind| format!("--kind {}", kind.as_str()));
        kinds.collect::<Vec<_>>().join(" ")
    };
    let (command, option) = match obligation {
        "test" => ("test", "--no-run".to_owned()),
        "fuzz" => ("test", "--no-run kind:fuzz".to_owned()),
        "features" => ("check", "--all-contexts".to_owned()),
        "msrv" => ("check", "--msrv".to_owned()),
        "targets" => ("check", String::new()),
        "doc" => ("doc", "--no-deps".to_owned()),
        _ if wanted.profile == "dev" => ("check", kinds()),
        _ => ("check", format!("{} --profile {}", kinds(), wanted.profile)),
    };
    let packages = parsed.values("package").map(crate::format::response::quote_shell);
    let mut scope: Vec<String> = packages.map(|package| format!("-p {package}")).collect();
    if scope.is_empty() {
        scope.push("--workspace".to_owned());
    }
    let [options, _] = rebuilt(parsed);
    let line = [crate::PROGRAM, command, &scope.join(" "), &option].map(str::to_owned);
    let mut words: Vec<String> = line.into_iter().chain(options).collect();
    words.retain(|word| !word.is_empty());
    words.join(" ")
}

/// The obligation of `sr ci` whose items the build of `wanted` covers: `fuzz` for a replay of the fuzz
/// crates, `test` for another run of `tests`, `doc` for docs, else `check`.
fn obligation(wanted: &plan::Request, tests: bool) -> &'static str {
    match (tests, wanted.kinds.contains(&CrateKind::Fuzz)) {
        (true, true) => "fuzz",
        (true, false) => "test",
        (false, _) if wanted.docs.is_some() => "doc",
        (false, _) => "check",
    }
}

/// What the run of a plan does after its build: nothing, the program of `sr run`, the run units of `sr test` and
/// `sr bench` in their class, the campaigns or the one input of `sr fuzz`, the record of each run unit of
/// `sr test --bundle` in place of its run, into its cell, or the run units of a bundle of `sr test --run-bundle` with no
/// build.
#[derive(Clone, Copy)]
enum After<'n> {
    Nothing(Option<&'n std::cell::Cell<Vec<crate::exec::Placed>>>),
    Program(&'n Named, Option<&'n Path>),
    Tests(Class),
    Fuzz(&'n Fuzz),
    Bundle(&'n std::cell::Cell<Option<crate::exec::Bundle>>),
    Unbundle(&'n crate::exec::Runnable),
}

/// The seed of `sr test --seed`: 1 to 16 hex digits. SR0004 for another value.
fn seed(parsed: &Parsed) -> Result<Option<u64>, Failed> {
    let Some(value) = parsed.value("seed") else {
        return Ok(None);
    };
    let hex = (1..=16).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit());
    match u64::from_str_radix(value, 16) {
        Ok(seed) if hex => Ok(Some(seed)),
        _ => {
            let error = Diagnostic::error("SR0004", format!("`{value}` is not a valid value for `--seed`"))
                .help("give 1 to 16 hex digits, such as the seed of a failed test that SR5077 names");
            Err(fail(error, EXIT_USAGE))
        }
    }
}

/// The run of the plan `wanted` of the command line in `mode`: the diagnostics of rustc, then one summary
/// line. SR5003 when a crate had errors. After it, the program of `sr run`, or each run of `sr test`.
async fn build(
    runtime: &rt::Context,
    (parsed, ci): (&Parsed, Option<(&Ci, Option<&plan::Context>)>),
    (mode, mut wanted, after): (Mode, plan::Request, After<'_>),
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<Option<Executable>, Failed> {
    let inputs = inputs(parsed)?;
    let edits = edits(runtime, parsed).await?;
    let request = Request {
        locked: parsed.flag("locked"),
        held: ci.map(|(ci, _)| &ci.held),
        worker: environment.worker,
        // In `sr ci`, the option verifies the passes of the tests alone.
        verify_reuse: ci.is_none() && parsed.flag("verify-reuse"),
        ..inputs.request()
    };
    // `sr fuzz` names its own work, as `sr doc` does.
    let verb = match (mode, wanted.docs.is_some(), after) {
        (_, true, _) => "Documenting",
        (_, false, After::Fuzz(_)) => "Fuzzing",
        (_, false, After::Tests(Class::Exclusive)) => "Benchmarking",
        (_, false, After::Tests(Class::Shared) | After::Unbundle(_)) if !parsed.flag("no-run") => "Testing",
        (Mode::Build, false, _) => "Building",
        (Mode::Check, false, _) => "Checking",
    };
    // The event records of JSON mode follow what stdout already holds.
    drop(stdout.flush());
    let (operation, feed) = Operation::build(verb, format, environment, &inputs.counts);
    let streamed = feed.is_some();
    let fail_fast = parsed.flag("fail-fast");
    let since = parsed.value("since");
    // The words of `sr test` before `--` select its tests.
    let selector = match after {
        After::Tests(Class::Shared) => selector(parsed)?,
        _ => None,
    };
    // `sr fuzz --seed` is the seed of libFuzzer, not of the entropy of a test run.
    let seed = match after {
        After::Tests(Class::Shared) | After::Unbundle(_) => seed(parsed)?,
        _ => None,
    };
    if seed.is_some() && !crate::exec::TRACED {
        let warning = Diagnostic::warning(
            "SR5070",
            "the tracer does not run on this host, so `--seed` fixes no entropy",
        );
        super::report(stderr, stdout, &warning, format, environment);
    }
    let failed = parsed.flag("failed");
    // A comparison must stay within the requested full run. It cannot verify a saved pass or a draft.
    let probe_shared = !fail_fast
        && !failed
        && edits.is_none()
        && since.is_none()
        && selector.is_none()
        && !parsed.flag("verify-reuse")
        && !parsed.flag("no-capture")
        && parsed.rest.is_empty();
    let mut fixtures = Vec::<(String, String)>::new();
    for value in parsed.values("fixture") {
        let Some((name, target)) = crate::project::fixture(value).filter(|(name, _)| {
            !fixtures
                .iter()
                .any(|(key, _)| crate::sys::process::same_variable(key, name))
        }) else {
            let error = Diagnostic::error("SR0004", "`--fixture` needs a distinct variable and a workspace binary")
                .help("use `--fixture NAME=PACKAGE/BIN` with a variable that Subrosa does not control");
            return Err(fail(error, EXIT_USAGE));
        };
        fixtures.push((name.to_owned(), target.to_owned()));
    }
    if !fixtures.is_empty() {
        wanted.crates = fixtures.iter().map(|(_, bin)| bin.clone()).collect();
        wanted.crates.sort_unstable();
        wanted.crates.dedup();
    }
    let unset: Vec<_> = parsed.values("unset-env").collect();
    if unset.iter().any(|name| !crate::sys::process::variable_name(name)) {
        let error = Diagnostic::error("SR0004", "`--unset-env` takes a variable name")
            .help("give a name such as `SSH_AUTH_SOCK`");
        return Err(fail(error, EXIT_USAGE));
    }
    let tests = |class| {
        let text = inputs
            .env
            .vars
            .iter()
            .map(|(name, value)| (name, std::ffi::OsStr::new(value)));
        let native = inputs
            .env
            .unreadable
            .iter()
            .map(|(name, value)| (name, value.as_os_str()));
        let env = text
            .chain(native)
            .filter(|(name, _)| !unset.iter().any(|key| crate::sys::process::same_variable(name, key)))
            .map(|(name, value)| (name.clone(), value.to_owned()))
            .collect();
        // `cargo bench` gives each bench `--bench` first, and criterion reads it.
        let bench = (class == Class::Exclusive).then(|| OsString::from("--bench"));
        // The query sets the root `[test]` of the project.
        Tests {
            args: bench.into_iter().chain(parsed.rest.iter().cloned()).collect(),
            env,
            fixtures,
            class,
            no_capture: parsed.flag("no-capture"),
            no_run: parsed.flag("no-run"),
            failed,
            seed,
            verify_reuse: parsed.flag("verify-reuse"),
            fail_fast: fail_fast.then(Arc::default),
            probe_shared,
            bless: parsed.flag("bless"),
            selector: selector.clone(),
            coverage: parsed
                .values("coverage")
                .filter_map(|value| Coverage::ALL.into_iter().find(|format| format.as_str() == value))
                .collect(),
            ..Tests::default()
        }
    };
    let test = |tests, feed| rt::boxed(|| query::test(runtime, &request, (&wanted, since), (fail_fast, feed), tests));
    let mut candidate = None;
    let (answer, program) = match (after, edits) {
        (After::Nothing(_) | After::Tests(_), Some(edits)) => {
            let tests = match after {
                After::Tests(class) => Some(tests(class)),
                _ => None,
            };
            let purpose = match parsed.flag("accept") {
                true => edit::Purpose::Accept,
                false => edit::Purpose::Check,
            };
            let what = (&wanted, mode, tests);
            let drafted = rt::boxed(|| edit::candidate(runtime, &request, what, (edits, purpose), (fail_fast, feed)));
            let answer = drafted.await.map(|(build, found)| {
                candidate = Some(found);
                build
            });
            (answer, None)
        }
        (After::Nothing(_), None) => (
            rt::boxed(|| query::execute(runtime, &request, (&wanted, since), mode, fail_fast, feed)).await,
            None,
        ),
        (After::Unbundle(bundled), _) => {
            let tests = Tests {
                bundled: Some(bundled.clone()),
                ..tests(Class::Shared)
            };
            (
                rt::boxed(|| query::unbundled(runtime, &request, (fail_fast, feed), tests)).await,
                None,
            )
        }
        (After::Bundle(_), _) => {
            let tests = Tests {
                bundle: Some(crate::exec::Bundle::default()),
                ..tests(Class::Shared)
            };
            (test(tests, feed).await, None)
        }
        (After::Tests(class), None) => (test(tests(class), feed).await, None),
        (After::Fuzz(fuzz), _) => {
            let mut tests = Tests {
                fuzz: Some(fuzz.clone()),
                ..tests(Class::Shared)
            };
            // One input prints its output, as `--no-capture` prints it.
            tests.no_capture |= matches!(fuzz, Fuzz::Input(_));
            (test(tests, feed).await, None)
        }
        (After::Program(named, root), _) => {
            let request = Request {
                start: root.unwrap_or(request.start),
                ..request
            };
            let mut program = None;
            let ran = rt::boxed(|| query::run(runtime, &request, &wanted, named, (fail_fast, feed)));
            let answer = ran.await.map(|(mut build, found)| {
                program = found.map(|run| {
                    let (version, guard) = build.tool.take().unzip();
                    let artifact = build.placed.as_ref().and_then(|placed| {
                        let first = placed.first()?;
                        Some((first.krate.clone(), first.files.first()?.written?, version?))
                    });
                    Executable { run, artifact, guard }
                });
                build
            });
            (answer, program)
        }
    };
    let elapsed = operation.end();
    // The worker gives the warnings of a build that it takes.
    let kept = answer.result.iter().filter(|run| !run.handed);
    for warning in (answer.warnings.iter()).chain(kept.flat_map(|run| &run.warnings)) {
        super::report(stderr, stdout, warning, format, environment);
    }
    super::lock::report(&answer.resolved, false, format, environment, (stdout, stderr));
    let mut run = answer.result.map_err(|errors| (errors, EXIT_FAILED))?;
    if run.handed {
        super::written(stdout, stderr);
        return match super::worked(runtime, elapsed, answer.run.moved).await {
            Ok(super::EXIT_OK) => Ok(None),
            Ok(code) => Err((Vec::new(), code)),
            Err(failed) => Err(fail(failed, EXIT_FAILED)),
        };
    }
    if let After::Nothing(Some(slice)) = after
        && let Some(placed) = &run.placed
    {
        slice.set(placed.to_vec());
    }
    // The build of a bundle ran no test, so it ends as a build.
    if let After::Bundle(held) = after {
        held.set(run.report.tests.take().and_then(|tests| tests.bundle));
    }
    let obligation = obligation(&wanted, matches!(after, After::Tests(_) | After::Unbundle(_)));
    if let Some((ci, context)) = ci {
        ci.cover(obligation, context, &run);
    }
    if let Some(selection) = &run.selection {
        selected(selection, format, (stdout, stderr));
        if let Some(github) = environment.github {
            github.selection(selection);
        }
    }
    // The JUnit report holds each run, also when one failed. Its directory is made first, as Nextest makes
    // it, so a command of Nextest keeps its path.
    let junit = parsed.value("junit");
    let unwritten = junit.and_then(|path| {
        let report = super::junit::report(&runs(&run.report));
        let dir = Path::new(path).parent().filter(|dir| !dir.as_os_str().is_empty());
        let written = dir
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(path, report));
        let error = written.err()?;
        Some(Diagnostic::error(
            "SR5027",
            format!("cannot write the JUnit report `{path}`: {error}"),
        ))
    });
    // `sr fuzz` that runs no campaign fails.
    let unfuzzed = match (after, &run.outcome) {
        (After::Fuzz(_), Ok(_)) => unfuzzed(&wanted, &run.report),
        _ => Vec::new(),
    };
    // `--minimize` counts the inputs of each corpus that it wrote. Only a command that passes writes them.
    let mut corpora = String::new();
    if format == Format::Human && parsed.flag("minimize") {
        for tested in runs(&run.report) {
            if let Some(result) = &tested.minimized {
                let counts = corpus_counts(result);
                writeln!(corpora, "Minimized the corpus of {}{counts}", tested.named()).unwrap_or_default();
            }
        }
    }
    let page = run.page.clone();
    let name = match after {
        After::Program(..) | After::Bundle(_) => "build",
        After::Tests(_) if parsed.flag("no-run") => "build",
        _ => environment
            .check
            .unwrap_or_else(|| parsed.commands.first().map_or("build", |command| command.name)),
    };
    let mut name = super::ci::named(name, ci.and_then(|(_, context)| context));
    // The check `check` of `sr ci` builds the fuzz crates apart, in their own profile.
    if ci.is_some() && obligation == "check" && wanted.kinds == [CrateKind::Fuzz] {
        name.push_str(" (fuzz)");
    }
    // A term with `!`, and the one package of a context, can leave out each test. Only another term can be a typo.
    run.left_out |= run.unselected.is_some()
        && (ci.is_some_and(|(_, context)| context.is_some())
            || (run.report.tests.iter().filter_map(|tests| tests.selector.as_ref()))
                .all(|selector| selector.text.split(' ').all(|word| word.starts_with('!'))));
    let reported = finished(
        run,
        (
            &wanted.profile,
            &rebuilt(parsed),
            ci.map(|_| rebuild(obligation, &wanted, parsed)).as_deref(),
        ),
        (elapsed, streamed, Some(&name)),
        format,
        environment,
        (stdout, stderr),
    );
    // `sr doc --open` opens the page of its first root crate after a success, once the output of the run is written,
    // because a browser of the terminal takes the terminal. A browser that does not start leaves the docs and the exit
    // code as they are.
    if reported.is_ok() && parsed.flag("open") {
        super::written(stdout, stderr);
        let warning = match page.as_deref().map(crate::sys::process::open) {
            None => Some(
                Diagnostic::warning("SR4028", "no page to open: the request documents no root crate").help(
                    "the root crates are the library and the binaries of each package that the request names. A crate with `doc = false` is no root crate",
                ),
            ),
            Some(Ok(())) => None,
            Some(Err((Some(program), error))) => Some(
                Diagnostic::warning(
                    "SR5004",
                    format!("cannot start `{}` to open the docs: {error}", program.display()),
                )
                .help("set `BROWSER` to the program that opens a page"),
            ),
            Some(Err((None, error))) => Some(
                Diagnostic::warning("SR5004", format!("the shell of Windows cannot open the docs: {error}"))
                    .help("set `BROWSER` to the program that opens a page"),
            ),
        };
        if let Some(warning) = warning {
            super::report(stderr, stdout, &warning, format, environment);
        }
    }
    let mut unwritten: Vec<Diagnostic> = unwritten.into_iter().chain(unfuzzed).collect();
    if let Some(candidate) = candidate {
        match format {
            Format::Human => writeln!(
                stderr,
                "Candidate {} · {}{}",
                if candidate.passed { "passed" } else { "failed" },
                count(candidate.edits.len(), "edit"),
                if candidate.accepted { ", written" } else { "" }
            )
            .unwrap_or_default(),
            Format::Json => super::emit(stdout, records::candidate(&candidate).as_bytes()),
        }
        unwritten.extend(candidate.refused);
    }
    match (reported, unwritten.is_empty()) {
        (Ok(()), true) => {
            stderr.push_str(&corpora);
            Ok(program)
        }
        (Ok(()), false) => Err((unwritten, EXIT_FAILED)),
        (Err((mut errors, code)), _) => {
            errors.extend(unwritten);
            Err((errors, code))
        }
    }
}

/// The edit set of `--edits`: the file, or standard input for `-`. `None` with no
/// `--edits`. SR0017 for an edit set that does not read.
async fn edits(runtime: &rt::Context, parsed: &Parsed) -> Result<Option<Vec<crate::format::edits::Edit>>, Failed> {
    let Some(file) = parsed.value("edits") else {
        return Ok(None);
    };
    let (budget, named) = (runtime.buffers().clone(), file.to_owned());
    let read = runtime
        .blocking(0, move || match named.as_str() {
            "-" => budget.read(std::io::stdin().lock(), 0),
            _ => (crate::sys::fs::read(Path::new(&named), &budget))
                .and_then(|(_, bytes)| bytes.ok_or_else(|| std::io::ErrorKind::IsADirectory.into())),
        })
        .await;
    let invalid = |message: String| {
        let help = "give one object on each line: `{\"path\": …, \"base\": …, \"content\": …}`";
        fail(Diagnostic::error("SR0017", message).help(help), EXIT_USAGE)
    };
    let bytes = read.map_err(|error| invalid(format!("cannot read the edit set `{file}`: {error}")))?;
    (crate::format::edits::read(&bytes))
        .map(Some)
        .map_err(|(line, cause)| invalid(format!("line {line} of the edit set holds no edit: {cause}")))
}

/// SR0006 for `--accept` with no `--edits`, and SR0005 for `--edits` with an option of other work. SR0005 too for
/// `--verify-reuse` of the build of one plan with an option of another build.
fn candidate(parsed: &Parsed, runs: bool) -> Result<(), Failed> {
    if parsed.flag("accept") && !parsed.flag("edits") {
        let error = Diagnostic::error("SR0006", "`--accept` needs `--edits`").help("give the edit set with `--edits`");
        return Err(fail(error, EXIT_USAGE));
    }
    let edits = (
        "edits",
        "checks one candidate",
        ["plan", "since", "all-contexts", "msrv"],
    );
    let repeat = (
        "verify-reuse",
        "verifies one build of the saved files",
        ["plan", "edits", "all-contexts", "msrv"],
    );
    for (long, work, others) in std::iter::once(edits).chain((!runs).then_some(repeat)) {
        if let Some(other) = others.iter().find(|other| parsed.flag(long) && parsed.flag(other)) {
            let error = Diagnostic::error("SR0005", format!("`--{long}` {work}, and `--{other}` other work"))
                .help("give one of them");
            return Err(fail(error, EXIT_USAGE));
        }
    }
    Ok(())
}

/// The errors of `sr fuzz` in `wanted` for the report `report`. Each named crate that `requires`
/// leaves out is SR4006, as `sr run` gives it, also when another campaign ran. With no campaign, a plan from which
/// `requires` leaves out each fuzz crate is SR4006, and SR4003 says that no root package has a fuzz crate.
fn unfuzzed(wanted: &plan::Request, report: &Report) -> Vec<Diagnostic> {
    let Some(tests) = report.tests.as_ref() else {
        return Vec::new();
    };
    let waiting: Vec<&str> = (tests.skipped.iter())
        .filter(|skipped| skipped.kind == CrateKind::Fuzz)
        .map(|skipped| skipped.krate.as_str())
        .collect();
    let help = "enable them with `--features`";
    let mut named: Vec<&String> = (wanted.crates.iter())
        .filter(|name| waiting.contains(&name.as_str()))
        .collect();
    named.sort_unstable();
    named.dedup();
    let mut errors: Vec<Diagnostic> = (named.into_iter())
        .map(|name| {
            let message = format!("`{name}` is in no plan: its package does not enable each feature that it requires");
            Diagnostic::error("SR4006", message).help(help)
        })
        .collect();
    if errors.is_empty() && tests.ran.is_empty() {
        errors.push(match waiting.is_empty() {
            false => {
                let message =
                    "no fuzz crate is in the plan: each one requires a feature that its package does not enable";
                Diagnostic::error("SR4006", message).help(help)
            }
            true => Diagnostic::error("SR4003", "no root package has a fuzz crate")
                .help("name a package that has a fuzz crate with `-p`, or declare a crate of kind `fuzz`"),
        });
    }
    errors
}

/// The counts of `minimized` for a line of human output: `: 3 inputs, 2 files removed, 1 file added`. A file that takes
/// new bytes counts as one removed and one added.
fn corpus_counts(minimized: &Minimized) -> String {
    let edits = &minimized.edits;
    let added = edits.iter().filter(|(edit, _)| edit.bytes.is_some()).count();
    let removed = edits.iter().filter(|(edit, _)| edit.base.is_some()).count();
    format!(
        ": {}, {} removed, {} added",
        count(minimized.inputs, "input"),
        count(removed, "file"),
        count(added, "file")
    )
}

/// The counters of `campaign` for a line of human output: `: 20000 runs, 3 new inputs, seed 1`, with each count that it
/// has.
fn counters(campaign: &Campaign) -> String {
    let counts = [
        campaign
            .runs
            .map(|runs| count(usize::try_from(runs).unwrap_or(usize::MAX), "run")),
        campaign
            .new
            .map(|new| count(usize::try_from(new).unwrap_or(usize::MAX), "new input")),
        campaign.seed.map(|seed| format!("seed {seed}")),
    ];
    let counts: Vec<String> = counts.into_iter().flatten().collect();
    match counts.is_empty() {
        true => String::new(),
        false => format!(": {}", counts.join(", ")),
    }
}

/// The run units of `report`, in the order of the plan.
fn runs(report: &Report) -> Vec<&Tested> {
    let mut ran: Vec<_> = report.tests.iter().flat_map(|tests| &tests.ran).collect();
    ran.sort_unstable_by_key(|(test, _)| *test);
    ran.into_iter().map(|(_, tested)| tested.as_ref()).collect()
}

/// How many tests of `ran` the words `select` of `[test]` leave out. An argument of the harness and a `ui` crate that
/// replaces a test filter others.
fn deselected(ran: &[&Tested], select: &Selector) -> usize {
    (ran.iter())
        .flat_map(|tested| tested.cases.iter().map(move |(name, case)| (tested, name, *case)))
        .filter(|(tested, name, case)| {
            let krate = tested.set.as_ref().unwrap_or(&tested.krate);
            let krate = (&*tested.package, &**krate, tested.harness.kind(tested.kind));
            *case == Case::Filtered && !select.takes(&[(krate, Some(name))])
        })
        .count()
}

/// Reports what the run of a plan in `profile` did: SR5005 for each action that built another tree, the
/// diagnostics of rustc, the records of JSON mode, and the output of each run unit. Gives an outcome row when `name`
/// holds the name of the operation. SR5003 when a crate had errors, whose help gives the command `rebuild` of a build of
/// `sr ci` ([`rebuild`]). SR5077 for each failed test and SR5017 when a run failed. A failed run of `sr fuzz` gives
/// SR5062. The command of SR5062 and of SR5077 takes the words `rebuilt` ([`rebuilt`]).
fn finished(
    run: Build,
    (profile, rebuilt, rebuild): (&str, &[Vec<String>; 2], Option<&str>),
    (elapsed, streamed, name): (Duration, bool, Option<&str>),
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    use std::borrow::Cow;

    let (report, page, trial) = (&run.report, &run.page, &run.trial);
    let root = report.feed.as_deref().and_then(Feed::root);
    // A trial shows each line of its import report for a Cargo behavior that it does not keep, and with `--format
    // json`, each line (first-use spec, "A visible report").
    let class = |line: &Diagnostic| crate::project::import::Class::of(line.code);
    for line in &run.trial_report {
        if format == Format::Json || class(line) == Some(crate::project::import::Class::Unsupported) {
            super::report(stderr, stdout, line, format, environment);
        }
    }
    for &(action, ours, theirs) in &report.findings {
        let warning = Diagnostic::warning("SR5005", format!("action {action} built another tree for its key"))
            .note(format!("the record holds {ours}, and this run built {theirs}"))
            .note("a key misses an input, or a tool is not deterministic");
        super::report(stderr, stdout, &warning, format, environment);
    }
    for warning in report.remote_error.iter().chain(&report.left_out) {
        super::report(stderr, stdout, warning, format, environment);
    }
    team_usage(&report.remote, format, stdout, stderr);
    let ran = report.ran;
    // SR5003 lists compiler errors and denied lints. A script or a worker can fail without either.
    let mut failed = Cow::Borrowed(report.failed.as_slice());
    let reused = match &run.outcome {
        Ok(outcome) => outcome.done().count().saturating_sub(ran),
        Err(_) => {
            let mut reused = report.reused_failures;
            let log = &report.log;
            for event in &log.events {
                match event.kind {
                    Kind::End(End::Reused, _) => reused += 1,
                    Kind::End(End::Failed, _) if format == Format::Json && (event.action as usize) < log.planned() => {
                        let name = log.name(event.action);
                        let known = report.failed.binary_search_by(|krate| krate.as_str().cmp(name));
                        if known.is_err() {
                            failed.to_mut().push(name.to_owned());
                        }
                    }
                    _ => {}
                }
            }
            if let Cow::Owned(names) = &mut failed {
                names.sort_unstable();
            }
            reused.saturating_sub(run.ahead)
        }
    };
    match format {
        Format::Human if !streamed => {
            for text in &report.rendered {
                stderr.push_str(&super::reported(text, root, environment));
                super::spill(stdout, stderr);
            }
        }
        Format::Human => {}
        Format::Json => {
            for placed in run.placed.iter().flat_map(|placed| placed.iter()) {
                for file in &placed.files {
                    super::emit(stdout, records::artifact(placed, &file.path).as_bytes());
                }
            }
            for asked in &report.asked {
                super::emit(stdout, records::asked(asked).as_bytes());
            }
            let record = records::build(profile, ran, reused, &failed);
            super::emit(stdout, record.as_bytes());
        }
    }
    let repeated = report.verified.as_ref().map_or(&[][..], |(repeated, _)| repeated);
    if let Some((_, elapsed)) = &report.verified {
        let bytes = repeated.iter().map(|one| one.bytes).sum();
        let of = |wanted: fn(&Verdict) -> bool| repeated.iter().filter(|one| wanted(&one.verdict)).count();
        let [matched, differed, unverified] = [
            of(|verdict| matches!(verdict, Verdict::Matched)),
            of(|verdict| matches!(verdict, Verdict::Differed(_))),
            of(|verdict| matches!(verdict, Verdict::Unverified(_))),
        ];
        match format {
            Format::Human => {
                for one in repeated {
                    if let Verdict::Unverified(reason) = &one.verdict {
                        writeln!(stderr, "Unverified {}: {reason}", one.action()).unwrap_or_default();
                    }
                }
                writeln!(
                    stderr,
                    "Ran {} again in {} · {matched} matched · {differed} differed · {unverified} unverified · {bytes} \
                     bytes compared",
                    count(repeated.len(), "reused unit"),
                    super::term::duration(*elapsed)
                )
                .unwrap_or_default();
            }
            Format::Json => {
                for one in repeated {
                    super::emit(stdout, records::repeated(one).as_bytes());
                }
                let counts = [
                    ("matched", matched as u64),
                    ("differed", differed as u64),
                    ("unverified", unverified as u64),
                    ("bytes", bytes),
                    ("us", rt::micros(*elapsed)),
                ];
                super::emit(stdout, records::verification(&counts).as_bytes());
            }
        }
    }
    let ran_tests = runs(report);
    let mut reuse = query::reuse::Summary::default();
    let mut team = 0;
    for (case, _) in ran_tests.iter().flat_map(|tested| tested.reports()) {
        team += usize::from(case.origin.is_some_and(|origin| origin.team));
        reuse.add(&case);
    }
    let reused_passes = |detail: &mut String| {
        if team > 0 {
            write!(detail, " ({} reused, {team} from the team store)", reuse.reused).unwrap_or_default();
        } else if reuse.reused > 0 {
            write!(detail, " ({} reused from this machine)", reuse.reused).unwrap_or_default();
        }
    };
    let counts = reuse.cases;
    let has_failed_test = ran_tests.iter().any(|tested| tested.failed());
    if let Some(github) = environment.github {
        github.build(profile, (ran, reused), report.tests.is_some().then_some(counts));
        if let Some(root) = root {
            github.rooted(root);
        }
    }
    let noun = match report.tests.as_ref().map(|tests| (tests.class, tests.fuzz.as_ref())) {
        Some((Class::Exclusive, _)) => "benchmark",
        Some((_, Some(Fuzz::Input(_)))) => "input",
        Some((_, Some(Fuzz::Minimize))) => "minimization",
        Some((_, Some(_))) => "campaign",
        _ => "test",
    };
    let merged = report.tests.as_ref().and_then(|tests| tests.merged.as_ref());
    let skipped = report
        .tests
        .iter()
        .flat_map(|tests| &tests.skipped)
        .map(Skipped::warning);
    for warning in ran_tests.iter().flat_map(|tested| tested.warnings()).chain(skipped) {
        super::report(stderr, stdout, &warning, format, environment);
    }
    let shown = noun == "benchmark" || report.tests.as_ref().is_some_and(|tests| tests.no_capture);
    let verifying = report.tests.as_ref().is_some_and(|tests| tests.verify_reuse);
    // The real path of the current directory: the base of each path that the report shows.
    let dir = (std::env::current_dir())
        .and_then(|dir| crate::sys::fs::real(&dir))
        .unwrap_or_default();
    match format {
        // The output of a bench is its result, so it prints also when the bench passed. So does each output of
        // `--no-capture`.
        Format::Human => {
            if noun == "test" && reuse.executed > 0 {
                writeln!(stderr, "{} executed", reuse.executed).unwrap_or_default();
                for (reason, count) in &reuse.reasons {
                    let label = match reason {
                        crate::exec::reuse::Reason::Failure => "Previous run failed",
                        _ => reason.label(),
                    };
                    writeln!(stderr, "  {count:>5}  {label}").unwrap_or_default();
                }
                for group in &reuse.groups {
                    super::timings::environment_changes(stderr, group, true);
                }
            }
            if verifying {
                let (passes, differed) = (reuse.verified, reuse.differed);
                writeln!(
                    stderr,
                    "{} selected · {} eligible · {} ran for verification · {} matched · {} excluded · {} unconfirmed",
                    reuse.selected(),
                    reuse.candidates,
                    reuse.fresh,
                    passes - differed,
                    reuse.selected() - reuse.candidates,
                    reuse.candidates - passes
                )
                .unwrap_or_default();
                let noun = if passes == 1 { "pass" } else { "passes" };
                writeln!(stderr, "Verified {passes} reused {noun} · {differed} differed").unwrap_or_default();
            }
            if counts[Case::Omitted as usize] > 0 {
                for tested in &ran_tests {
                    for (at, (_, case)) in tested.cases.iter().enumerate() {
                        if *case == Case::Omitted {
                            writeln!(
                                stderr,
                                "Omitted {} because its observed inputs are unchanged.",
                                tested.case(at)
                            )
                            .unwrap_or_default();
                        }
                    }
                }
            }
            if has_failed_test
                && environment.check.is_none()
                && let Some(name) = name
            {
                let [passed, failed, ..] = counts;
                let mut detail = format!("{} failed", count(failed, noun));
                if passed > 0 {
                    write!(detail, " · {passed} passed").unwrap_or_default();
                    reused_passes(&mut detail);
                }
                super::term::outcome(stderr, name, "failed", elapsed, &detail);
            }
            for tested in ran_tests.iter().filter(|tested| tested.failed() || shown) {
                output((stdout, stderr), tested, environment);
            }
            // The counters of a campaign are its result. A campaign that passed names each input
            // that it found, such as a slow unit, as SR5062 names those of a failed campaign.
            for tested in &ran_tests {
                if let Some(campaign) = &tested.campaign {
                    writeln!(stderr, "Fuzzed {}{}", tested.named(), counters(campaign)).unwrap_or_default();
                    for found in campaign.found.iter().filter(|_| !tested.failed()) {
                        let path = found.blob.path.display();
                        writeln!(stderr, "Found the {} input `{path}`", found.kind).unwrap_or_default();
                    }
                }
            }
            // `--bless` names each expected file that it wrote. A failed run wrote none.
            let written = ran_tests.iter().filter(|_| run.outcome.is_ok());
            for blessed in written.filter_map(|tested| tested.blessed.as_ref()) {
                let path = blessed.path.strip_prefix(&dir).unwrap_or(&blessed.path);
                writeln!(stderr, "Wrote `{}`", crate::sys::fs::slashed(path)).unwrap_or_default();
            }
        }
        Format::Json if report.tests.is_some() => {
            for tested in &ran_tests {
                super::emit(stdout, records::test(tested).as_bytes());
            }
            if let Some(merged) = merged {
                super::emit(stdout, records::coverage(profile, merged).as_bytes());
            }
            super::emit(stdout, records::tests(ran_tests.len(), &reuse).as_bytes());
        }
        Format::Json => {}
    }
    // The reports of a coverage run are written also when a test failed, as the JUnit report is.
    // A verified pass whose fresh run differed fails the run too.
    let mut failing = differed(&ran_tests, &dir);
    failing.extend(repeated.iter().filter_map(Verified::error));
    for diagnostic in merged.iter().flat_map(|merged| &merged.diagnostics) {
        match diagnostic.severity {
            crate::diagnostic::Severity::Error => failing.push(diagnostic.clone()),
            _ => super::report(stderr, stdout, diagnostic, format, environment),
        }
    }
    if format == Format::Human
        && let Some(merged) = merged.filter(|merged| !merged.reports.is_empty())
    {
        writeln!(stderr, "Coverage {}", covered_line(merged)).unwrap_or_default();
    }
    // A crate that only a denied warning failed keeps its result, so the outcome is whole while the build fails. So
    // does a build whose input changed after its read. Its errors can come from either state, so its
    // SR5032 comes with them.
    let outcome = match (run.outcome, report.failed.is_empty(), run.stale) {
        (Ok(_), true, None) => Ok(()),
        (Ok(_), _, stale) => Err(stale.into_iter().collect()),
        (Err(mut errors), _, stale) => {
            errors.extend(stale);
            Err(errors)
        }
    };
    // Words that select no test fail the run: a typo in a name selects none. A run of no test
    // does not show it when the selection of `--since` leaves out a root that the words can take. A part of a test name
    // takes each libtest binary and the doctests of each library, so with `--since` a typo in such a part can pass.
    let [passed, failed, ignored, _, unstarted, omitted] = counts;
    let unselected = (report.tests.as_ref())
        .and_then(|tests| tests.selector.as_ref())
        .filter(|_| !run.left_out && passed + failed + ignored + unstarted + omitted == 0);
    match outcome {
        Ok(_) if has_failed_test => {
            let mut errors = failed_tests(&ran_tests, (counts, noun), (rebuilt, root), format);
            errors.extend(failing);
            Err((errors, EXIT_FAILED))
        }
        Ok(_) if !failing.is_empty() => Err((failing, EXIT_FAILED)),
        Ok(_) if let Some(selector) = unselected => {
            let (from, help) = match run.unselected {
                Some(_) => (
                    " of `[test] select`",
                    "correct the key in the root `subrosa.toml`, or run each test with `sr test 'test:*'`",
                ),
                None => (
                    "",
                    "name a package, a crate, a kind, or a part of the name of a test that the run holds",
                ),
            };
            let message = format!("`{}`{from} selects no test", selector.text);
            Err((vec![Diagnostic::error("SR5047", message).help(help)], EXIT_FAILED))
        }
        Ok(_) => {
            if format == Format::Human
                && let Some(name) = name
            {
                let default = match name {
                    "test" => "test",
                    "bench" => "bench",
                    "fuzz" => "fuzz",
                    _ => "dev",
                };
                let mut detail = Vec::new();
                if profile != default {
                    detail.push(format!("profile {profile}"));
                }
                for (n, what) in [(ran, "compiled"), (reused, "reused")] {
                    if n > 0 {
                        detail.push(format!("{} {what}", count(n, "unit")));
                    }
                }
                if ran == 0 && reused == 0 && run.left_out {
                    detail.push("no work selected".to_owned());
                }
                let mut detail = detail.join(" · ");
                if let Some(tests) = &report.tests {
                    let [passed, _, ignored, filtered, _, omitted] = counts;
                    if !detail.is_empty() {
                        detail.push_str(" · ");
                    }
                    write!(detail, "{} passed", count(passed, noun)).unwrap_or_default();
                    reused_passes(&mut detail);
                    let left_out = match (run.unselected, &tests.selector) {
                        (Some(crates), Some(select)) => {
                            [(deselected(&ran_tests, select), "test"), (crates, "test crate")]
                        }
                        _ => [(0, ""); 2],
                    };
                    let filtered = filtered - left_out[0].0;
                    for (n, what) in [(ignored, "ignored"), (filtered, "filtered"), (omitted, "omitted")] {
                        if n > 0 {
                            write!(detail, ", {n} {what}").unwrap_or_default();
                        }
                    }
                    let left_out = left_out.into_iter().filter(|(n, _)| *n > 0);
                    let left_out: Vec<String> = left_out.map(|(n, what)| count(n, what)).collect();
                    if !left_out.is_empty() {
                        write!(detail, " · `[test] select` left out {}", and(&left_out)).unwrap_or_default();
                    }
                }
                super::term::outcome(stderr, name, "passed", elapsed, &detail);
                let shown = |path: &Path| {
                    let path = crate::sys::fs::real(path).unwrap_or_else(|_| path.to_path_buf());
                    crate::sys::fs::slashed(path.strip_prefix(&dir).unwrap_or(&path))
                };
                // `sr doc` names the page of its first root crate, as `cargo doc` does.
                if let Some(page) = &page {
                    writeln!(stderr, "Generated `{}`", shown(page)).unwrap_or_default();
                }
                // A trial names the directory of its outputs, which `sr clean` removes, and the other classes of its
                // report as counts.
                if let Some(trial) = &trial {
                    writeln!(
                        stderr,
                        "Trial outputs in `{}`. Run `sr import` to keep the project.",
                        shown(trial)
                    )
                    .unwrap_or_default();
                    let [unsupported, boundary, facility] = [
                        crate::project::import::Class::Unsupported,
                        crate::project::import::Class::Boundary,
                        crate::project::import::Class::Facility,
                    ]
                    .map(|wanted| {
                        run.trial_report
                            .iter()
                            .filter(|line| class(line) == Some(wanted))
                            .count()
                    });
                    let facilities = match facility {
                        1 => "1 native facility".to_owned(),
                        facility => format!("{facility} native facilities"),
                    };
                    if unsupported + boundary + facility > 0 {
                        writeln!(
                            stderr,
                            "Import report: {unsupported} unsupported above, {boundary} at a boundary, {facilities}. `sr \
                             import --check` gives each line."
                        )
                        .unwrap_or_default();
                    }
                }
            }
            Ok(())
        }
        Err(mut errors) => {
            // A run that ended during the build reports beside its failure.
            if has_failed_test {
                errors.extend(failed_tests(&ran_tests, (counts, noun), (rebuilt, root), format));
            }
            let again = |error: Diagnostic| match rebuild {
                Some(command) => error.help(format!("compile it again with `{command}`")),
                None => error,
            };
            errors.extend(failed_crates(report).map(again));
            errors.extend(failing);
            Err((errors, EXIT_FAILED))
        }
    }
}

/// SR5076 for each pass of `ran` that `--verify-reuse` ran fresh and that differed. It names the case, the origin of its
/// record, both outcomes, the seed of the fresh runs, each observed input whose value differs between the two traces,
/// and the files in `target/` that keep the output of the first and of the last fresh process, each from `dir`, the
/// current directory. A later fresh process that passed names the test as flaky, and not reuse as the cause.
fn differed(ran: &[&Tested], dir: &Path) -> Vec<Diagnostic> {
    let now = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)).map_or(0, |now| now.as_secs());
    let shown =
        |path: &std::path::PathBuf| format!("`{}`", crate::sys::fs::slashed(path.strip_prefix(dir).unwrap_or(path)));
    let mut errors = Vec::new();
    for tested in ran {
        for verified in &tested.verified {
            let Some(differed) = &verified.differed else { continue };
            let named = tested.case(verified.case);
            let message = match differed.outcome {
                Fresh::Flaky => {
                    format!("{named} passed in its record, failed in a fresh run, and passed in a later fresh run")
                }
                Fresh::Failed => format!("{named} passed in its record, and failed in each fresh run"),
                Fresh::Absent => format!("{named} passed in its record, and its fresh run gave it no result"),
                Fresh::Ended { first, flaky: false } => format!(
                    "{named} passed in its record and in each fresh run, and each fresh process ended with {}",
                    status(&Ok(first))
                ),
                Fresh::Ended { first, flaky: true } => format!(
                    "{named} passed in its record and in each fresh run, a fresh process ended with {}, and a later \
                     one with exit 0",
                    status(&Ok(first))
                ),
            };
            let mut error = Diagnostic::error("SR5076", message).note(format!(
                "the record comes from a run on this machine that began {} ago, and its pass took {}",
                span(now.saturating_sub(verified.origin.time)),
                duration(Duration::from_micros(verified.origin.micros))
            ));
            if let Some(seed) = tested.seed(verified.case) {
                error = error.note(format!("each fresh run took the seed {seed:016x} of the record"));
            }
            error = error.note(match &differed.inputs {
                Ok(inputs) if inputs.is_empty() => {
                    "no observed input differs between the trace of the record and that of the last fresh run"
                        .to_owned()
                }
                Ok(inputs) => format!(
                    "these observed inputs differ between the trace of the record and that of the last fresh run: {}",
                    inputs.join(", ")
                ),
                Err(reason) => format!("the last fresh run gives no inputs to compare: {reason}"),
            });
            let files: Vec<String> = differed.outputs.iter().map(shown).collect();
            error = error
                .note(format!(
                    "a record of a pass keeps no output, so these files keep the output of the first and of the last \
                     fresh run: {}",
                    files.join(", ")
                ))
                .note("the record grants no later reuse");
            errors.push(match differed.outcome {
                Fresh::Flaky | Fresh::Ended { flaky: true, .. } => {
                    error.help("make the test give one outcome for one set of inputs: a flaky pass stands for no run")
                }
                Fresh::Failed | Fresh::Absent | Fresh::Ended { flaky: false, .. } => error.help(
                    "the test reads an input that subrosa does not observe: report the test and both outputs to subrosa",
                ),
            });
        }
    }
    errors
}

/// A span of `seconds` for people, in its largest whole unit: `45 s`, `12 min`, `3 h`, or `2 d`.
fn span(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3_600 => format!("{} min", seconds / 60),
        3_600..86_400 => format!("{} h", seconds / 3_600),
        _ => format!("{} d", seconds / 86_400),
    }
}

/// The line of a coverage run: the covered lines and functions of its lcov report, then each report.
fn covered_line(merged: &Merged) -> String {
    let share = |[ran, count]: [u64; 2], noun: &str| {
        let percent = if count == 0 {
            100.0
        } else {
            ran as f64 * 100.0 / count as f64
        };
        format!("{percent:.1}% of {count} {noun}")
    };
    let counts = merged.counts.map(|counts| {
        format!(
            "{}, {} · ",
            share(counts.lines, "lines"),
            share(counts.functions, "functions")
        )
    });
    format!("{}{}", counts.unwrap_or_default(), merged.reports.join(", "))
}

/// Reports what `--since` selected: in JSON, one `comparison` record, a `change` record for each changed
/// path, and a `selection` record for each unit of the whole plan. In human text, one line.
fn selected(selection: &Selection, format: Format, (stdout, stderr): (&mut impl Write, &mut String)) {
    match format {
        Format::Json => {
            super::emit(stdout, records::comparison(selection).as_bytes());
            for change in selection.comparison.iter().flat_map(|comparison| &comparison.changes) {
                super::emit(stdout, records::change(change).as_bytes());
            }
            for choice in selection.units.iter().chain(&selection.removed) {
                super::emit(stdout, records::selection(choice).as_bytes());
            }
        }
        Format::Human => {
            let chosen = selection.units.iter().filter(|choice| choice.selected).count();
            let base = match &selection.comparison {
                Ok(comparison) => format!(" ({})", comparison.base),
                Err(_) => String::new(),
            };
            let line = match &selection.widened {
                Some(widened) => format!(
                    "Selected {} since `{}`{base}: {}\n",
                    count(chosen, "unit"),
                    selection.since,
                    widened.message()
                ),
                None => format!(
                    "Selected {} of {} since `{}`{base}\n",
                    chosen,
                    count(selection.units.len(), "unit"),
                    selection.since
                ),
            };
            stderr.push_str(&line);
        }
    }
}

/// How the last process of a run unit ended, or the code of the error that ended it.
pub(super) fn status(status: &Result<Status, Diagnostic>) -> String {
    status_text(status.as_ref().copied().map_err(|error| error.code))
}

pub(super) fn status_text(status: Result<Status, &str>) -> String {
    match status {
        Ok(Status::Exited(code)) => format!("exit {code}"),
        Ok(Status::Signaled(signal)) => format!("signal {signal}"),
        Ok(Status::Deadline) => "deadline".to_owned(),
        Ok(Status::Cancelled) => "stopped".to_owned(),
        Ok(Status::CaptureFailed) => "output not stored".to_owned(),
        Err(code) => code.to_owned(),
    }
}

/// Writes the output of the run unit `tested`, when it wrote some: a line that names it in `stderr`, then its standard
/// output and its standard error from the store, as it wrote them, after the text that `stderr` holds (see
/// [`super::streamed`]). A case that ran in a process of its own has its own output and line. In GitHub Actions, the
/// workflow commands stop around them.
fn output((stdout, stderr): (&mut impl Write, &mut String), tested: &Tested, environment: Environment) {
    let alone = tested.alone.iter().map(|alone| {
        let named = tested.case(alone.case);
        (named, &alone.status, [&alone.stdout, &alone.stderr])
    });
    // A case of a `ui` crate shows by its file.
    let shown = match tested.set {
        Some(_) => format!("`{}` of {}", tested.krate, tested.named()),
        None => tested.named(),
    };
    let whole = (tested.alone.is_empty()).then_some((shown, &tested.status, [&tested.stdout, &tested.stderr]));
    for (named, ended, blobs) in whole.into_iter().chain(alone) {
        if blobs.iter().all(|blob| blob.is_none()) {
            continue;
        }
        // A compile-fail case starts no process, so no status ends it.
        let ended = match tested.harness {
            Harness::Ui => String::new(),
            _ => format!(" ({})", status(ended)),
        };
        let group = environment.github.is_some();
        if group {
            stderr.push_str("::group::Test output\n");
        }
        writeln!(stderr, "Output of {named}{ended}:").unwrap_or_default();
        let stop = environment.github.map(|github| github.stop());
        if let Some((stop, _)) = &stop {
            stderr.push_str(stop);
        }
        for blob in blobs.into_iter().flatten() {
            super::streamed(stdout, stderr, &blob.path);
        }
        if let Some((_, resume)) = &stop {
            stderr.push_str(resume);
        }
        if group {
            stderr.push_str("::endgroup::\n");
        }
    }
}

/// SR5003 for the crates of `report` that had errors, else `None`.
pub(super) fn failed_crates(report: &Report) -> Option<Diagnostic> {
    if report.failed.is_empty() {
        return None;
    }
    let crates = count(report.failed.len(), "crate");
    let message = format!("build failed · {crates} had errors ({})", report.failed.join(", "));
    let mut error = Diagnostic::error("SR5003", message);
    // A dependency names where it is in the build.
    for path in &report.dependencies {
        let package = path.rsplit(" → ").next().unwrap_or_default();
        error = error.note(format!("`{package}` is a dependency: {path}"));
    }
    if report.denied > 0 {
        let warnings = count(report.denied, "warning");
        error = error.note(format!("the `[lints]` of the project deny {warnings} above"));
    }
    for unsaid in &report.unsaid {
        error = error.note(unsaid);
    }
    Some(error)
}

/// The errors of `build`: those of its outcome, SR5032 when an input changed while it ran, and SR5003 ([`failed_crates`]).
/// The errors of a build whose input changed can come from either state, so SR5032 comes with them. A compiler can end
/// with no text, and SR5003 then holds the only reason.
pub(super) fn build_errors(build: &Build) -> Vec<Diagnostic> {
    (build.outcome.as_ref().err().into_iter().flatten().cloned())
        .chain(build.stale.clone())
        .chain(failed_crates(&build.report))
        .collect()
}

/// The errors of the failed runs of `ran`, whose cases are of the kind `noun`: each error that ended a run, then SR5062
/// for a failed run of `sr fuzz`, whose command takes the options of `rebuilt`, or SR5077 for each failed case of a test or a
/// benchmark ([`failed`]), then SR5017 with the counts of the cases. A panic names a file below `root`.
fn failed_tests(
    ran: &[&Tested],
    ([passed, failed, _, _, unstarted, _], noun): ([usize; 6], &str),
    (rebuilt, root): (&[Vec<String>; 2], Option<&Path>),
    format: Format,
) -> Vec<Diagnostic> {
    // A case that ran in a process of its own holds the error that ended it, and its run unit holds a copy.
    let statuses = ran.iter().flat_map(|tested| {
        let suite = tested.alone.is_empty().then_some(&tested.status);
        suite.into_iter().chain(tested.alone.iter().map(|alone| &alone.status))
    });
    let mut errors: Vec<Diagnostic> = statuses.filter_map(|status| status.as_ref().err()).cloned().collect();
    // One runner serves each test of the target, so one error names it for all of them.
    let lacks = |error: &Diagnostic| error.code == "SR5085";
    let first = errors.iter().position(lacks);
    let mut at = 0..;
    errors.retain(|error| (at.next() == first) || !lacks(error));
    let run = |tested: &&&Tested| tested.failed() && !tested.status.as_ref().is_err_and(lacks);
    for tested in ran.iter().filter(run) {
        match tested.fuzz_failure(&rebuilt[0]) {
            Some(error) => errors.push(error),
            None if matches!(noun, "test" | "benchmark") => errors.extend(self::failed(tested, (noun, rebuilt), root)),
            // A run of `sr fuzz` that SR5062 does not report ended with the error of its status.
            None => {}
        }
    }
    // Specific failures already give the cause. Keep the count when it explains an interrupted run or is a record.
    if format == Format::Human && unstarted == 0 && !errors.is_empty() {
        return errors;
    }
    let message = format!("{noun} failed · {failed} of {} failed", count(passed + failed, noun));
    let mut error = Diagnostic::error("SR5017", message);
    if unstarted > 0 {
        let unstarted = count(unstarted, noun);
        error = error.note(format!(
            "{unstarted} did not start, because `--fail-fast` stops at the first failure"
        ));
    }
    errors.push(error);
    errors
}

/// The most bytes of the output of a process that subrosa reads for the line of its panic.
const PANIC_OUTPUT: u64 = 16 << 20;
/// The most bytes of a source file that subrosa reads to show the line of a panic.
const PANIC_SOURCE: u64 = 1 << 20;

/// SR5077 for each failed case of `tested`, whose cases are of the kind `noun`, or for its run when no case of it failed.
/// Each one shows where the test panicked last, when its output names a file below `root`, and its help gives the
/// command that runs it again ([`again`]). Only a panic of the thread of the case counts, as libtest names it, so a
/// panic of a child process of the case does not. An input of a fuzz crate runs alone on the main thread of its
/// process, so each panic in its output counts, as does each panic in the output of a run. The one case of a crate with
/// a harness of its own is its run, and no thread has its name. subrosa reads each output and each file that a panic
/// names once.
fn failed(tested: &Tested, (noun, rebuilt): (&str, &[Vec<String>; 2]), root: Option<&Path>) -> Vec<Diagnostic> {
    let named = tested.named();
    let ended = |status| match tested.harness {
        // A compile-fail case starts no process, so no status ends it.
        Harness::Ui => String::new(),
        _ => format!(": {}", self::status(status)),
    };
    let mut cases = tested
        .reports()
        .filter(|(case, _)| case.outcome == Case::Failed)
        .peekable();
    let whole = cases.peek().is_none().then(|| {
        let message = format!("{named} failed{}", ended(&tested.status));
        (message, None, None, tested.tree.1)
    });
    let each = cases.map(|(case, alone)| {
        let message = format!(
            "`{}` of {named} failed{}",
            case.name,
            ended(alone.map_or(&tested.status, |alone| &alone.status))
        );
        let seed = alone.and_then(|alone| alone.entropy).or(tested.tree.1);
        (message, Some(case.name), alone, seed)
    });
    let shared = std::cell::OnceCell::new();
    let mut sources = FastMap::default();
    (whole.into_iter().chain(each))
        .map(|(message, name, alone, entropy)| {
            let mut error = Diagnostic::error("SR5077", message);
            let at = root.and_then(|root| {
                let own = alone.map(|alone| panics([&alone.stdout, &alone.stderr]));
                let (each, last) =
                    (own.as_ref()).unwrap_or_else(|| shared.get_or_init(|| panics([&tested.stdout, &tested.stderr])));
                let threaded =
                    tested.harness != Harness::Custom && (alone.is_none() || tested.harness == Harness::Libtest);
                let panic = match name.filter(|_| threaded) {
                    Some(thread) => each.get(thread),
                    None => last.as_ref(),
                };
                source(panic?, root, &mut sources)
            });
            if let Some((file, text, span)) = at {
                error = error.with_source(file, text).label(span, "the test panicked here");
            }
            if let Some(dir) = alone.map_or(&tested.kept, |alone| &alone.kept) {
                error = error.note(format!("it left files in `{}`", dir.display()));
            }
            if entropy.is_some_and(|entropy| entropy.host) {
                error = error.note("its process also read entropy of the host, which the seed does not give again");
            }
            let seed = entropy.map(|entropy| entropy.seed);
            error.help(format!(
                "run it again with `{}`",
                again(tested, name, (noun, rebuilt), seed)
            ))
        })
        .collect()
}

/// Repeat a failure with the same build options, seed and harness arguments.
/// Name the crate and kind before the listed case so other binaries need no discovery.
/// A custom harness takes its crate. A benchmark takes its package.
fn again(tested: &Tested, name: Option<&str>, (noun, rebuilt): (&str, &[Vec<String>; 2]), seed: Option<u64>) -> String {
    let quote = crate::format::response::quote_shell;
    let command = if noun == "benchmark" { "bench" } else { "test" };
    let mut line = format!("{} {command} -p {}", crate::PROGRAM, quote(&tested.package));
    let [options, rest] = rebuilt;
    for option in options {
        line.push(' ');
        line.push_str(option);
    }
    if command == "test" {
        if tested.kind == CrateKind::Fuzz {
            line.push_str(" kind:fuzz");
        }
        let krate = quote(&format!("crate:{}", tested.shown()));
        write!(line, " {krate}").unwrap_or_default();
        if let Some(case) = name.and_then(|name| tested.harness.listed_name(name)) {
            let kind = tested.harness.kind(tested.kind);
            let term = quote(&format!("test:{}", case.replace(' ', "*")));
            write!(line, " kind:{kind} {term}").unwrap_or_default();
        }
        if let Some(seed) = seed {
            write!(line, " --seed {seed:016x}").unwrap_or_default();
        }
    }
    if !rest.is_empty() {
        line.push_str(" --");
        for word in rest {
            line.push(' ');
            line.push_str(word);
        }
    }
    line
}

/// A panic as its output names it: the file, the line from one, and the column from one.
type Located = (String, u32, u32);

/// The last panic of each thread that the output in `blobs` names, by the name of the thread, then the last panic of
/// any thread. subrosa reads at most [`PANIC_OUTPUT`] bytes of each blob.
fn panics(blobs: [&Option<crate::exec::Blob>; 2]) -> (FastMap<String, Located>, Option<Located>) {
    use std::io::{BufRead, Read};
    let (mut each, mut last) = (FastMap::default(), None);
    for blob in blobs.into_iter().flatten() {
        let Ok(file) = std::fs::File::open(&blob.path) else {
            continue;
        };
        for line in std::io::BufReader::new(file.take(PANIC_OUTPUT))
            .split(b'\n')
            .map_while(Result::ok)
        {
            let line = String::from_utf8_lossy(&line);
            if let Some(panic) = crate::exec::panicked(line.trim_end_matches('\r')) {
                let located = (panic.file.to_owned(), panic.line, panic.column);
                each.insert(panic.thread.to_owned(), located.clone());
                last = Some(located);
            }
        }
    }
    (each, last)
}

/// Where the panic `located` is, when it names a file below `root`: the file as the panic names it, with `/`, the text
/// of the file to the end of the line of the panic, and the span of that line from the column of the panic. `None` when
/// subrosa cannot read the file, or the file has no such column. `sources` holds the text of each file that subrosa read before, or `None` for a file
/// that it could not read, so it reads each file once.
fn source(
    (file, line, column): &Located,
    root: &Path,
    sources: &mut FastMap<String, Option<String>>,
) -> Option<(String, String, std::ops::Range<usize>)> {
    use std::io::Read;
    let text = sources.entry(file.clone()).or_insert_with(|| {
        let real = crate::sys::fs::real(&root.join(file))
            .ok()
            .filter(|real| real.starts_with(root))?;
        let mut text = String::new();
        std::fs::File::open(real)
            .ok()?
            .take(PANIC_SOURCE)
            .read_to_string(&mut text)
            .ok()?;
        Some(text)
    });
    let text = text.as_deref()?;
    let start: usize = text.split_inclusive('\n').take(*line as usize - 1).map(str::len).sum();
    let shown = text.get(start..)?.split('\n').next()?;
    let from = start + shown.char_indices().nth(*column as usize - 1)?.0;
    let end = start + shown.trim_end().len();
    let text = text.get(..start + shown.len())?.to_owned();
    Some((crate::sys::fs::slashed(Path::new(file)), text, from..end.max(from + 1)))
}

/// The plan for people: one line for each unit, then each action with its invocation. `roots` holds the units that
/// the request names.
fn human(
    out: &mut impl Write,
    planned: &Planned,
    names: &Interner,
    roots: &BitSet<Unit>,
    explain: bool,
) -> std::io::Result<()> {
    let (units, actions) = (&planned.units, &planned.actions);
    let mut line = String::new();
    for (id, unit) in Id::range(units.units.len()).zip(&units.units) {
        line.clear();
        write!(line, "unit {} ", id.index()).unwrap_or_default();
        label(&mut line, names, unit, false);
        line.push_str(if roots.contains(id) { " root [" } else { " [" });
        for (index, &(feature, cause)) in unit.features.iter().enumerate() {
            if index > 0 {
                line.push_str(", ");
            }
            line.push_str(names.text(feature));
            if explain {
                write!(line, " ({})", cause.describe(names)).unwrap_or_default();
            }
        }
        line.push_str("]\n");
        out.write_all(line.as_bytes())?;
    }
    let mut env = String::new();
    for index in 0..actions.len() {
        let (unit, run) = actions.unit(index);
        line.clear();
        write!(line, "action {index} ").unwrap_or_default();
        label(&mut line, names, &units.units[unit], run);
        line.push_str(": ");
        env.clear();
        let needs = explain.then(|| actions.needs(units, index));
        let key = needs
            .as_ref()
            .and_then(|needs| actions.planned_key(units, names, index, needs));
        let human = Human {
            line: &mut line,
            env: explain.then_some(&mut env),
        };
        let mut sink = (human, key);
        actions.lower(units, names, index, &mut sink);
        let (mut human, key) = sink;
        if explain {
            manifest_env(planned, &mut human);
        }
        line.push('\n');
        if let Some(needs) = needs {
            line.push_str("  needs [");
            for (index, need) in needs.iter().enumerate() {
                let comma = if index > 0 { ", " } else { "" };
                write!(line, "{comma}{} {}", need.action, artifact(need.artifact)).unwrap_or_default();
            }
            match key {
                Some(key) => writeln!(line, "] key {}", key.finish()).unwrap_or_default(),
                None => line.push_str("] key pending\n"),
            }
            line.push_str(&env);
            line.push('\n');
        }
        out.write_all(line.as_bytes())?;
    }
    // The steps of a doc request that the request documents, each with the steps that it waits for under
    // `--explain`.
    for (index, step) in actions.steps.iter().enumerate().filter(|(_, step)| step.requested) {
        line.clear();
        write!(line, "step {index} ").unwrap_or_default();
        label(&mut line, names, &units.units[step.unit.index()], false);
        line.push_str(if step.shared { " shared: " } else { " local: " });
        env.clear();
        let mut human = Human {
            line: &mut line,
            env: explain.then_some(&mut env),
        };
        actions.doc(units, names, index, &mut human);
        line.push('\n');
        if explain {
            let after: Vec<String> = listed(&actions.steps, &step.after)
                .map(|early| early.to_string())
                .collect();
            writeln!(line, "  after [{}]", after.join(", ")).unwrap_or_default();
            line.push_str(&env);
            line.push('\n');
        }
        out.write_all(line.as_bytes())?;
    }
    Ok(())
}

/// Each step of `after` that the plan of `steps` lists: a step that the request documents. A step waits only for a step
/// that runs. So the plan names no step in `after` that it does not list.
fn listed<'s>(steps: &'s [Step], after: &'s [u32]) -> impl Iterator<Item = u32> + 's {
    (after.iter().copied()).filter(|&early| steps[early as usize].requested)
}

/// An invocation for people: the program and each argument go to `line`. With `--explain`, the directory and each
/// variable go to `env`.
struct Human<'b> {
    line: &'b mut String,
    env: Option<&'b mut String>,
}

impl Sink for Human<'_> {
    fn program(&mut self, program: Arg<'_>) {
        text(self.line, program);
    }

    fn dir(&mut self, dir: Arg<'_>) {
        if let Some(env) = &mut self.env {
            env.push_str("  in ");
            text(env, dir);
            env.push_str(" env");
        }
    }

    fn arg(&mut self, arg: Arg<'_>) {
        self.line.push(' ');
        text(self.line, arg);
    }

    fn var(&mut self, name: &str, value: Arg<'_>) {
        if let Some(env) = &mut self.env {
            env.push(' ');
            env.push_str(name);
            env.push('=');
            text(env, value);
        }
    }
}

/// Shows each manifest variable with the same workspace root symbol as the working directory.
/// An action keys a variable when it reads it.
fn manifest_env(planned: &Planned, sink: &mut impl Sink) {
    for (name, value) in &planned.env {
        match value {
            crate::project::EnvValue::Text(value) => sink.var(name, Arg::Text(value)),
            crate::project::EnvValue::Path(path) => sink.var(
                name,
                Arg::At {
                    before: "",
                    at: Symbol::Root,
                    after: &format!("/{path}"),
                },
            ),
            // A plan reads no checkout. Only a compile gets the commit of `HEAD`, and its invocation does not key it.
            crate::project::EnvValue::Revision => {}
        }
    }
}

/// The plan as JSON Lines. `roots` holds the units that the request names.
fn json(out: &mut impl Write, planned: &Planned, names: &Interner, roots: &BitSet<Unit>) -> std::io::Result<()> {
    let (units, actions) = (&planned.units, &planned.actions);
    let mut w = Writer::new();
    let mut buffer = String::new();
    for (id, unit) in Id::range(units.units.len()).zip(&units.units) {
        records::line(out, &mut w, |w| {
            w.key("type");
            w.string("unit");
            w.key("index");
            w.u64(id.index() as u64);
            w.key("id");
            buffer.clear();
            write!(buffer, "{}", unit.id).unwrap_or_default();
            w.string(&buffer);
            w.key("package");
            w.string(names.text(unit.package));
            w.key("crate");
            w.string(names.text(unit.krate));
            w.key("kind");
            w.string(unit.kind.as_str());
            w.key("role");
            w.string(unit.role.as_str());
            w.key("triple");
            w.string(names.text(unit.triple));
            w.key("test");
            w.bool(unit.harness);
            w.key("root");
            w.bool(roots.contains(id));
            w.key("features");
            w.array_start();
            for &(feature, cause) in &unit.features {
                w.object_start();
                w.key("name");
                w.string(names.text(feature));
                w.key("cause");
                cause_json(w, names, cause);
                w.object_end();
            }
            w.array_end();
            w.key("cfg");
            w.array_start();
            for &cfg in &unit.cfg {
                w.string(names.text(cfg));
            }
            w.array_end();
            w.key("inputs");
            w.array_start();
            for input in &unit.inputs {
                w.object_start();
                w.key("link");
                match *input {
                    Input::Link { name, .. } => w.string(names.text(name)),
                    Input::File { .. } | Input::Run(_) | Input::Exe(_) => w.null(),
                }
                w.key("unit");
                w.u64(input.unit().index() as u64);
                if let Input::File { name, .. } = *input {
                    w.key("file");
                    w.string(names.text(name));
                }
                w.object_end();
            }
            w.array_end();
        })?;
    }
    for index in 0..actions.len() {
        let (unit, run) = actions.unit(index);
        let contract = actions.contract(units, names, index);
        let needs = actions.needs(units, index);
        records::line(out, &mut w, |w| {
            w.key("type");
            w.string("action");
            w.key("index");
            w.u64(index as u64);
            w.key("unit");
            w.u64(unit as u64);
            w.key("run");
            w.bool(run);
            let json = Json {
                w: &mut *w,
                buffer: &mut buffer,
                env: Vec::new(),
            };
            let mut sink = (json, actions.planned_key(units, names, index, &needs));
            actions.lower(units, names, index, &mut sink);
            let (mut json, key) = sink;
            manifest_env(planned, &mut json);
            json.end();
            w.key("needs");
            w.array_start();
            for need in &needs {
                w.object_start();
                w.key("action");
                w.u64(u64::from(need.action));
                w.key("artifact");
                w.string(artifact(need.artifact));
                w.object_end();
            }
            w.array_end();
            w.key("key");
            match key {
                Some(key) => {
                    buffer.clear();
                    write!(buffer, "{}", key.finish()).unwrap_or_default();
                    w.string(&buffer);
                }
                None => w.null(),
            }
            w.key("reads");
            let reads = Arg::At {
                before: "",
                at: Symbol::Root,
                after: &contract.reads,
            };
            string(w, &mut buffer, reads);
            w.key("processes");
            w.bool(contract.processes);
            w.key("uncached");
            match contract.uncached {
                Some(reason) => w.string(reason),
                None => w.null(),
            }
        })?;
    }
    // The steps of a doc request that the request documents, each with the steps that it waits for.
    for (index, step) in actions.steps.iter().enumerate().filter(|(_, step)| step.requested) {
        records::line(out, &mut w, |w| {
            w.key("type");
            w.string("step");
            w.key("index");
            w.u64(index as u64);
            w.key("unit");
            w.u64(step.unit.index() as u64);
            w.key("shared");
            w.bool(step.shared);
            let mut json = Json {
                w: &mut *w,
                buffer: &mut buffer,
                env: Vec::new(),
            };
            actions.doc(units, names, index, &mut json);
            json.end();
            w.key("after");
            w.array_start();
            for early in listed(&actions.steps, &step.after) {
                w.u64(u64::from(early));
            }
            w.array_end();
        })?;
    }
    Ok(())
}

/// An invocation in a JSON record: `program`, `dir`, `args`, and `env`. `buffer` holds a value
/// with a symbol. A lowering can give a variable between two arguments, so `env` follows the last argument.
struct Json<'w> {
    w: &'w mut Writer,
    buffer: &'w mut String,
    /// Each variable, with its value as text.
    env: Vec<(String, String)>,
}

impl Json<'_> {
    fn string(&mut self, value: Arg<'_>) {
        string(self.w, self.buffer, value);
    }

    /// Closes `args`, then writes `env`.
    fn end(self) {
        self.w.array_end();
        self.w.key("env");
        self.w.array_start();
        for (name, value) in &self.env {
            self.w.array_start();
            self.w.string(name);
            self.w.string(value);
            self.w.array_end();
        }
        self.w.array_end();
    }
}

impl Sink for Json<'_> {
    fn program(&mut self, program: Arg<'_>) {
        self.w.key("program");
        self.string(program);
    }

    fn dir(&mut self, dir: Arg<'_>) {
        self.w.key("dir");
        self.string(dir);
        self.w.key("args");
        self.w.array_start();
    }

    fn arg(&mut self, arg: Arg<'_>) {
        self.string(arg);
    }

    fn var(&mut self, name: &str, value: Arg<'_>) {
        let mut text = String::new();
        self::text(&mut text, value);
        self.env.push((name.to_owned(), text));
    }
}

/// `sr why feature <feature>`: the chain of causes of each unit that has the feature.
pub(super) async fn why(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let wanted = &parsed.args[0];
    let (package, feature) = wanted
        .split_once('/')
        .map_or((None, wanted.as_str()), |(package, feature)| (Some(package), feature));
    let planned = planned(
        runtime,
        parsed,
        (Mode::Build, &self::request(parsed, Mode::Build)?),
        format,
        environment,
        (stdout, stderr),
    )
    .await?;
    let names = planned.names.read();
    let units = &planned.units;
    let mut found = false;
    let mut w = Writer::new();
    for (index, unit) in units.units.iter().enumerate() {
        let has = unit.features.iter().any(|&(name, _)| names.text(name) == feature);
        if !has || package.is_some_and(|package| names.text(unit.package) != package) {
            continue;
        }
        found = true;
        let steps = chain(units, &names, index, feature);
        // A closed output ends the results. It is not a failure.
        let written = match format {
            Format::Human => {
                let mut text = String::new();
                label(&mut text, &names, unit, false);
                writeln!(text, " has `{feature}`").unwrap_or_default();
                for step in &steps {
                    writeln!(text, "  because {step}").unwrap_or_default();
                }
                stdout.write_all(text.as_bytes())
            }
            Format::Json => records::line(stdout, &mut w, |w| {
                w.key("type");
                w.string("why");
                w.key("unit");
                w.u64(index as u64);
                w.key("feature");
                w.string(feature);
                w.key("steps");
                w.strings(&steps);
            }),
        };
        if written.is_err() {
            break;
        }
    }
    if !found {
        let diagnostic = Diagnostic::error("SR4003", format!("no unit of the plan has the feature `{wanted}`"));
        return Err(fail(diagnostic, EXIT_FAILED));
    }
    Ok(())
}

/// The causes of `feature` in the unit at `index`, from the feature to the request.
fn chain(units: &plan::Units, names: &Interner, index: usize, feature: &str) -> Vec<String> {
    let mut steps = Vec::new();
    let mut at = (index, feature);
    // Each step moves to another feature or ends, and no feature repeats, so the chain ends.
    let mut seen = Vec::new();
    while !seen.contains(&at) {
        seen.push(at);
        let unit = &units.units[at.0];
        let Some(&(_, cause)) = unit.features.iter().find(|&&(name, _)| names.text(name) == at.1) else {
            break;
        };
        steps.push(cause.describe(names));
        let next = match cause {
            Cause::Feature(by) => Some((at.0, names.text(by))),
            Cause::Entry { from, by: Some(by), .. } => {
                let unit = (units.units.iter())
                    .position(|unit| unit.package == from && unit.features.iter().any(|&(name, _)| name == by));
                unit.map(|unit| (unit, names.text(by)))
            }
            Cause::Request | Cause::Entry { by: None, .. } | Cause::Domain { .. } => None,
        };
        match next {
            Some(next) => at = next,
            None => break,
        }
    }
    steps
}

fn cause_json(w: &mut Writer, names: &Interner, cause: Cause) {
    match cause {
        Cause::Request => w.string("request"),
        Cause::Feature(by) => {
            w.object_start();
            w.key("feature");
            w.string(names.text(by));
            w.object_end();
        }
        Cause::Entry { from, dep, by } => {
            w.object_start();
            w.key("package");
            w.string(names.text(from));
            w.key("entry");
            w.string(names.text(dep));
            w.key("feature");
            match by {
                Some(by) => w.string(names.text(by)),
                None => w.null(),
            }
            w.object_end();
        }
        Cause::Domain { from, dep } => {
            w.object_start();
            w.key("domain");
            w.string(names.text(from));
            w.key("entry");
            w.string(names.text(dep));
            w.object_end();
        }
    }
}

/// Appends a unit for people: `package/crate kind role triple`, with `test` for a test harness, or `run package` for
/// a run.
fn label(out: &mut String, names: &Interner, unit: &Unit, run: bool) {
    if run {
        out.push_str("run ");
        out.push_str(names.text(unit.package));
        return;
    }
    out.push_str(names.text(unit.package));
    out.push('/');
    out.push_str(names.text(unit.krate));
    out.push(' ');
    out.push_str(unit.kind.as_str());
    if unit.harness {
        out.push_str(" test");
    }
    for word in [" ", unit.role.as_str(), " ", names.text(unit.triple)] {
        out.push_str(word);
    }
}

/// Writes `value` as a JSON string. A value with a symbol is joined in `buffer` first.
fn string(w: &mut Writer, buffer: &mut String, value: Arg<'_>) {
    match value {
        Arg::Text(text) => w.string(text),
        Arg::At { .. } => {
            buffer.clear();
            text(buffer, value);
            w.string(buffer);
        }
    }
}

/// Appends an argument or a value, with its symbol in braces.
fn text(out: &mut String, value: Arg<'_>) {
    match value {
        Arg::Text(text) => out.push_str(text),
        Arg::At { before, at, after } => {
            out.push_str(before);
            out.push('{');
            out.push_str(at.name());
            match at {
                Symbol::Output(action) | Symbol::Link(action) | Symbol::Taken(action) => {
                    write!(out, ":{action}").unwrap_or_default();
                }
                Symbol::Exe(unit) | Symbol::File(unit) => write!(out, ":{}", unit.index()).unwrap_or_default(),
                _ => {}
            }
            out.push('}');
            out.push_str(after);
        }
    }
}

fn artifact(artifact: Artifact) -> &'static str {
    match artifact {
        Artifact::Metadata => "metadata",
        Artifact::Library => "library",
        Artifact::Executable => "executable",
        Artifact::Run => "run",
        Artifact::File => "file",
    }
}

/// Report the transfers of builds, tests and format checks with the same units.
pub(super) fn team_usage(
    remote: &crate::store::team::Measurement,
    format: Format,
    stdout: &mut impl Write,
    stderr: &mut String,
) {
    if remote.hits > 0 {
        match format {
            Format::Human => {
                writeln!(
                    stderr,
                    "Team cache · {} units · {} bytes · {} ms lookup · {} ms transfer · {} ms verification",
                    remote.hits,
                    remote.bytes,
                    remote.lookup.as_millis(),
                    remote.transfer.as_millis(),
                    remote.verify.as_millis()
                )
                .unwrap_or_default();
            }
            Format::Json => super::emit(stdout, records::remote(remote).as_bytes()),
        }
    }
}
