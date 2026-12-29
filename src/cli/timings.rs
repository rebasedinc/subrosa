//! `sr query timings`: where the time of the last build went. People get a table, and JSON Lines get one
//! record for each line of it. And `sr why rebuild`: why each action of a crate ran in the last build.
//! Both read the event log of the last build.

use std::{fmt::Write as _, io::Write, sync::Arc, time::Duration};

use super::{
    EXIT_FAILED, Environment, Failed, Format,
    args::Parsed,
    fail,
    query::{Operation, inputs, summary},
    records,
    term::{duration, text_width},
};
use crate::{
    diagnostic::Diagnostic,
    engine::Counts,
    format::{
        events::{End, Kind, Log, Wait, Why},
        json::Writer,
    },
    ops::{query, timings::Timings},
    sys::rt,
};

/// `sr query timings`.
pub(super) async fn run(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let (log, elapsed, counts) = last_build(runtime, parsed, format, environment, (stdout, stderr)).await?;
    let timings = Timings::of(log);
    let written = match format {
        Format::Human => stdout.write_all(table(&timings).as_bytes()),
        Format::Json => lines(stdout, &timings),
    };
    // A closed output ends the results. It is not a failure.
    written.unwrap_or_default();
    summary(stderr, format, "query timings", elapsed, &counts);
    Ok(())
}

/// `sr why rebuild <crate>`: for each action of the crate in the last build, how it ended, and why it ran. SR5008 when
/// the last build has no action of the crate.
pub(super) async fn rebuild(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let krate = &parsed.args[0];
    let (log, elapsed, counts) = last_build(runtime, parsed, format, environment, (stdout, stderr)).await?;
    let mut actions = (0..u32::try_from(log.planned()).unwrap_or(u32::MAX))
        .filter(|&action| log.name(action) == krate)
        .peekable();
    if actions.peek().is_none() {
        let message = format!("the last build has no action of the crate `{krate}`");
        return Err(fail(Diagnostic::error("SR5008", message), EXIT_FAILED));
    }
    let decisions = rebuilds(&log);
    let mut w = Writer::new();
    for action in actions {
        let (end, why) = decisions[action as usize];
        // A closed output ends the results. It is not a failure.
        let written = match format {
            Format::Human => writeln!(stdout, "{krate}, action {action}: {}", rebuilt(end, why)),
            Format::Json => records::line(stdout, &mut w, |w| {
                w.key("type");
                w.string("rebuild");
                w.key("crate");
                w.string(krate);
                w.key("action");
                w.u64(u64::from(action));
                w.key("end");
                match end {
                    Some(end) => w.string(end.reason()),
                    None => w.null(),
                }
                if let Some((reason, input)) = why.map(Why::reason) {
                    w.key("reason");
                    w.string(reason);
                    if let Some(input) = input {
                        w.key("input");
                        w.string(input);
                    }
                }
            }),
        };
        if written.is_err() {
            break;
        }
    }
    summary(stderr, format, "why rebuild", elapsed, &counts);
    Ok(())
}

pub(super) fn environment_changes(text: &mut String, group: &query::reuse::Group, aggregate: bool) {
    if aggregate {
        let noun = if group.cases == 1 { "test" } else { "tests" };
        writeln!(text, "  Environment #{} · {} {noun}", group.id, group.cases).unwrap_or_default();
    }
    for (label, names) in ["Added", "Removed", "Changed"].into_iter().zip(group.changes.iter()) {
        if !names.is_empty() {
            let names = names
                .iter()
                .map(|name| name.escape_debug().to_string())
                .collect::<Vec<_>>();
            writeln!(text, "    {label:<9}{}", names.join(", ")).unwrap_or_default();
        }
    }
}

/// Show the recorded decision without sampling the inputs of the test again.
pub(super) async fn reuse(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let selector = super::plan::selector(parsed)?;
    let inputs = inputs(parsed)?;
    let operation = Operation::start("Querying", format, environment, &inputs.counts);
    let answer = query::reuse::last(runtime, &inputs.request(), selector).await;
    let ((bytes, selected), elapsed) = operation.answer(answer, (stdout, stderr))?;
    if format == Format::Json {
        if let Some(group) = selected {
            // Keep a selected case self-contained, without repeating its names in the stored report.
            let mut w = Writer::new();
            group.write(&mut w);
            super::emit(
                stdout,
                bytes
                    .strip_suffix(b"}\n")
                    .ok_or_else(|| fail(query::reuse::missing(), EXIT_FAILED))?,
            );
            super::emit(stdout, b",\"environment\":");
            super::emit(stdout, w.text().as_bytes());
            super::emit(stdout, b"}\n");
        } else {
            super::emit(stdout, &bytes);
        }
    } else {
        if selected.is_none() {
            let groups = query::reuse::groups(&bytes).ok_or_else(|| fail(query::reuse::missing(), EXIT_FAILED))?;
            let mut text = String::new();
            for group in &groups {
                environment_changes(&mut text, group, true);
            }
            super::emit(stdout, text.as_bytes());
        }
        for (index, line) in crate::format::json::lines(&bytes).enumerate() {
            if crate::format::json::record_type(line.bytes).as_deref() == Some("reuse-summary") {
                break;
            }
            let case = query::reuse::Explanation::read(line.bytes)
                .ok_or_else(|| fail(query::reuse::missing(), EXIT_FAILED))?;
            let mut text = String::new();
            if index == 0 {
                writeln!(text, "Last recorded selection  {}  {}", case.operation, case.profile).unwrap_or_default();
            }
            write!(
                text,
                "{}::{}/{}  {}  ({})",
                case.package, case.kind, case.krate, case.name, case.scope
            )
            .unwrap_or_default();
            if let Some(recorded) = case.recorded.filter(|&reason| reason != case.previous) {
                write!(text, "\n  Recorded   {}", recorded.label()).unwrap_or_default();
            }
            write!(text, "\n  Previous   {}", case.previous.label()).unwrap_or_default();
            if let Some(group) = &selected {
                text.push('\n');
                environment_changes(&mut text, group, false);
                text.pop();
            } else if let Some(id) = case.group {
                write!(text, "  (environment #{id})").unwrap_or_default();
            } else if let Some(input) = case.input {
                write!(text, "  {input}").unwrap_or_default();
            }
            if case.execution == case.previous && matches!(case.outcome.as_ref(), "passed" | "failed") {
                text.push_str("\n  Execution  Ran the test");
            } else {
                write!(text, "\n  Execution  {}", case.execution.label()).unwrap_or_default();
            }
            writeln!(text, "\n  Result     {} · {}", case.outcome, case.result.label()).unwrap_or_default();
            if let Some(cause) = case.cause {
                writeln!(text, "  Cause      {cause}").unwrap_or_default();
            }
            if case.verification != "not-requested" {
                writeln!(text, "  Verification  {}", case.verification).unwrap_or_default();
            }
            super::emit(stdout, super::render::sanitize(&text).as_bytes());
        }
    }
    summary(stderr, format, "why reuse", elapsed, &inputs.counts);
    Ok(())
}

/// The event log of the last build, with the time that the read took and its counts.
async fn last_build(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(Log, Duration, Arc<Counts>), Failed> {
    let inputs = inputs(parsed)?;
    let request = inputs.request();
    let operation = Operation::start("Querying", format, environment, &inputs.counts);
    let answer = query::last_build(runtime, &request).await;
    let (log, elapsed) = operation.answer(answer, (stdout, stderr))?;
    Ok((log, elapsed, inputs.counts))
}

/// A retry keeps its action number. The last miss supplies the reason for the final run.
fn rebuilds(log: &Log) -> Vec<(Option<End>, Option<&Why>)> {
    let mut actions = vec![(None, None); log.actions.len()];
    for event in &log.events {
        if let Kind::End(end, _) = event.kind {
            actions[event.action as usize].0 = Some(end);
        }
    }
    for (action, why) in &log.reasons {
        actions[*action as usize].1 = Some(why);
    }
    actions
}

/// The last outcome and its rebuild reason. A rebuild reason cannot explain a compiler error.
fn rebuilt(end: Option<End>, why: Option<&Why>) -> String {
    let verb = match end {
        Some(End::Ran) => "ran",
        Some(End::Reused) => return "took its earlier result".to_owned(),
        Some(End::Failed) => "failed",
        Some(End::Skipped) => return "was skipped".to_owned(),
        None => "did not end",
    };
    let because = match why {
        None => return verb.to_owned(),
        Some(Why::New) => "it has no earlier result".to_owned(),
        Some(Why::File(path)) => format!("the file `{path}` changed"),
        Some(Why::Variable(name))
            if matches!(
                name.as_str(),
                "CARGO_MANIFEST_DIR" | "CARGO_MANIFEST_PATH" | "CARGO_TARGET_TMPDIR"
            ) || name.starts_with("CARGO_BIN_EXE_") =>
        {
            format!("its input `{name}` names a path in this checkout")
        }
        Some(Why::Variable(name)) => format!("the variable `{name}` changed"),
        Some(Why::Feature(name)) => format!("the feature `{name}` changed"),
        Some(Why::Flag(flag)) => format!("the flag `{flag}` changed"),
        Some(Why::Toolchain) => "the toolchain changed".to_owned(),
        Some(Why::Output(name)) => format!("the output of `{name}` changed"),
        Some(Why::Inputs) => "an input changed".to_owned(),
        Some(Why::Answer(query)) => format!("the answer of `{query}` changed"),
        Some(Why::Impure(reason)) => format!("its last run was not tracked: {reason}"),
    };
    let cause = super::render::sanitize(&because).replace('\n', "\\n");
    if end == Some(End::Failed) {
        format!("failed (rebuild reason: {cause})")
    } else {
        format!("{verb}, because {cause}")
    }
}

/// The kinds of end, in the order of [`Timings::ends`], with the words of the summary of a build, and the waits.
const ENDS: [&str; 4] = ["compiled", "reused", "failed", "skipped"];
const WAITS: [Wait; 8] = [
    Wait::Lane,
    Wait::Token,
    Wait::Producer,
    Wait::Claim,
    Wait::Cpu,
    Wait::Memory,
    Wait::Pressure,
    Wait::Exclusive,
];

/// The table for people.
fn table(timings: &Timings) -> String {
    let log = &timings.log;
    let micros = |micros: u64| duration(Duration::from_micros(micros));
    let width = (log.names.iter()).map(|name| text_width(name)).max().unwrap_or(0);
    let name = |action: u32| {
        let name = log.name(action);
        format!("{name}{}", " ".repeat(width - text_width(name)))
    };
    let ends: Vec<String> = (timings.ends.iter().zip(ENDS))
        .map(|(count, end)| format!("{count} {end}"))
        .collect();
    let [ran, _, failed, _] = timings.runs;
    let runs = match (ran + failed, failed) {
        (0, _) => String::new(),
        (runs, 0) => format!(" · {}", super::term::count(runs, "test run")),
        (runs, failed) => format!(" · {}, {failed} failed", super::term::count(runs, "test run")),
    };
    let mut out = format!(
        "Last build: {} on {} · {}{runs}\n\nCritical path\n",
        micros(timings.wall),
        super::term::count(log.tokens as usize, "token"),
        ends.join(", ")
    );
    let decisions = rebuilds(log);
    let mut variable = false;
    let mut explain = |out: &mut String, action: u32| {
        let (end, why) = decisions[action as usize];
        if matches!(end, Some(End::Ran | End::Failed)) && why.is_some() {
            variable |= matches!(why, Some(Why::Variable(_)));
            write!(out, "  · action {action} {}", rebuilt(end, why)).unwrap_or_default();
        }
        out.push('\n');
    };
    for step in &timings.critical {
        let (wait, run) = (micros(step.wait), micros(step.run));
        write!(out, "  {}  {wait:>7} waiting  {run:>7} running", name(step.action)).unwrap_or_default();
        if step.alone > 0 {
            write!(out, "  {} alone after metadata", micros(step.alone)).unwrap_or_default();
        }
        explain(&mut out, step.action);
    }
    out.push_str("\nSlowest actions, by the time of their process\n");
    for &(action, ran, codegen) in &timings.slowest {
        let share = codegen.map_or_else(String::new, |codegen| {
            format!(
                "  ~{}% after metadata",
                codegen.saturating_mul(100).checked_div(ran).unwrap_or(0)
            )
        });
        write!(out, "  {}  {:>7}{share}", name(action), micros(ran)).unwrap_or_default();
        explain(&mut out, action);
    }
    if variable {
        out.push_str(
            "\nCheck the variable in your environment, [env] and the build script's rustc-env output.\n\
             For build identifiers, see https://subrosa.sh/docs/explain-a-build#check-a-build-identifier\n",
        );
    }
    out.push_str("\nWaits\n");
    for (waits, reason) in timings.waits.iter().zip(WAITS) {
        let longest = (waits.longest).map_or_else(String::new, |(action, waited)| {
            format!(", longest {} ({})", micros(waited), log.name(action))
        });
        writeln!(
            out,
            "  for the {:<8}  {} in {}{longest}",
            reason.reason(),
            super::term::count(waits.count, "wait"),
            micros(waits.total)
        )
        .unwrap_or_default();
    }
    out.push_str("\nTokens\n");
    for (token, &busy) in timings.tokens.iter().enumerate() {
        let percent = busy * 100 / timings.wall.max(1);
        writeln!(
            out,
            "  token {:<4} {:>7} busy, {percent}% of the build",
            token + 1,
            micros(busy)
        )
        .unwrap_or_default();
    }
    out
}

/// One JSON record for each line of the table.
fn lines(out: &mut impl Write, timings: &Timings) -> std::io::Result<()> {
    let log = &timings.log;
    let mut w = Writer::new();
    records::line(out, &mut w, |w| {
        w.key("type");
        w.string("timings");
        w.key("operation");
        w.string(&log.operation);
        w.key("generation");
        w.u64(log.generation);
        w.key("wall");
        w.u64(timings.wall);
        w.key("tokens");
        w.u64(log.tokens.into());
        for (&count, end) in timings.ends.iter().zip(ENDS) {
            w.key(end);
            w.u64(count as u64);
        }
        let [ran, _, failed, _] = timings.runs;
        w.key("test_runs");
        w.u64((ran + failed) as u64);
        w.key("test_failures");
        w.u64(failed as u64);
    })?;
    let action = |w: &mut Writer, action: u32| {
        w.key("action");
        w.u64(action.into());
        w.key("crate");
        w.string(log.name(action));
    };
    for step in &timings.critical {
        records::line(out, &mut w, |w| {
            w.key("type");
            w.string("critical");
            action(w, step.action);
            w.key("wait");
            w.u64(step.wait);
            w.key("run");
            w.u64(step.run);
        })?;
    }
    for &(slow, ran, codegen) in &timings.slowest {
        records::line(out, &mut w, |w| {
            w.key("type");
            w.string("slowest");
            action(w, slow);
            w.key("duration");
            w.u64(ran);
            if let Some(codegen) = codegen {
                w.key("codegen");
                w.u64(codegen);
            }
        })?;
    }
    for (waits, reason) in timings.waits.iter().zip(WAITS) {
        records::line(out, &mut w, |w| {
            w.key("type");
            w.string("wait");
            w.key("reason");
            w.string(reason.reason());
            w.key("count");
            w.u64(waits.count as u64);
            w.key("total");
            w.u64(waits.total);
            if let Some((longest, waited)) = waits.longest {
                w.key("longest");
                w.u64(waited);
                action(w, longest);
            }
        })?;
    }
    for (token, &busy) in timings.tokens.iter().enumerate() {
        records::line(out, &mut w, |w| {
            w.key("type");
            w.string("token");
            w.key("token");
            w.u64(token as u64 + 1);
            w.key("busy");
            w.u64(busy);
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::events::{Action, Event};

    /// A retry of one action fails while another action of the same crate succeeds.
    /// A lookup by name or first miss blames the wrong input. Only the final attempt finishes alone.
    #[test]
    fn timings_explain_the_last_attempt_of_each_action() {
        let event = |at, action, kind| Event { at, action, kind };
        let timings = Timings::of(Log {
            tokens: 2,
            names: vec!["driver".to_owned()],
            actions: vec![Action { name: 0, needs: vec![] }; 2],
            events: vec![
                event(0, 0, Kind::Start),
                event(1, 1, Kind::Start),
                event(2, 0, Kind::Wait(Wait::Claim)),
                event(3, 0, Kind::Start),
                event(4, 0, Kind::Metadata),
                event(5, 1, Kind::End(End::Ran, 4)),
                event(9, 0, Kind::End(End::Failed, 6)),
            ],
            reasons: vec![
                (0, Why::Variable("OLD".to_owned())),
                (1, Why::File("src/lib.rs".to_owned())),
                (0, Why::Variable("BUILD_ID".to_owned())),
            ],
            ..Log::default()
        });
        let output = table(&timings);
        let lines: Vec<_> = output.lines().filter(|line| line.starts_with("  driver ")).collect();
        let failure = "action 0 failed (rebuild reason: the variable `BUILD_ID` changed)";
        assert!(
            lines[0].ends_with(&format!("4µs alone after metadata  · {failure}")),
            "{output}"
        );
        assert!(
            lines[1].ends_with(&format!("~83% after metadata  · {failure}")),
            "{output}"
        );
        assert!(
            lines[2].ends_with("action 1 ran, because the file `src/lib.rs` changed"),
            "{output}"
        );
        assert!(!output.contains("OLD"), "{output}");
        assert_eq!(
            output
                .lines()
                .filter(|line| line.contains("rustc-env"))
                .collect::<Vec<_>>(),
            ["Check the variable in your environment, [env] and the build script's rustc-env output."]
        );
    }
}
