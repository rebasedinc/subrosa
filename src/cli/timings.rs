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
    let mut w = Writer::new();
    for action in actions {
        let why = (log.reasons.iter()).find_map(|(of, why)| (*of == action).then_some(why));
        let end = (log.events.iter()).find_map(|event| match event.kind {
            Kind::End(end, _) if event.action == action => Some(end),
            _ => None,
        });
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

/// How an action ended in the last build, and why it ran: `ran, because the file `src/lib.rs` changed`.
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
        Some(Why::Variable(name)) => format!("the variable `{name}` changed"),
        Some(Why::Feature(name)) => format!("the feature `{name}` changed"),
        Some(Why::Flag(flag)) => format!("the flag `{flag}` changed"),
        Some(Why::Toolchain) => "the toolchain changed".to_owned(),
        Some(Why::Output(name)) => format!("the output of `{name}` changed"),
        Some(Why::Inputs) => "an input changed".to_owned(),
        Some(Why::Answer(query)) => format!("the answer of `{query}` changed"),
        Some(Why::Impure(reason)) => format!("its last run was not tracked: {reason}"),
    };
    format!("{verb}, because {because}")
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
    for step in &timings.critical {
        let (wait, run) = (micros(step.wait), micros(step.run));
        writeln!(out, "  {}  {wait:>7} waiting  {run:>7} running", name(step.action)).unwrap_or_default();
    }
    out.push_str("\nSlowest actions, by the time of their process\n");
    for &(action, ran, codegen) in &timings.slowest {
        let share = codegen.map_or_else(String::new, |codegen| {
            format!(
                "  codegen {}%",
                codegen.saturating_mul(100).checked_div(ran).unwrap_or(0)
            )
        });
        writeln!(out, "  {}  {:>7}{share}", name(action), micros(ran)).unwrap_or_default();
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
