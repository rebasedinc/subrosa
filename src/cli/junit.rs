//! The JUnit report of `sr test --junit <file>`: the XML that CI systems read, from what the `case`, `test`,
//! and `tests` records give. Each run unit is one `testsuite`, and each case that ran or that its source ignores is one
//! `testcase`. A filtered case did not run, so it is not in the report. A failed case holds the output of its process,
//! as Nextest stores it by default.

use std::fmt::Write as _;

use crate::exec::{Blob, Case, Tested};

/// The report of the run units `ran`, in their order. A failed case has a `failure` with the status of its run, an
/// ignored case is `skipped`, and a flaky case passes with a `flakyFailure` (the form of Maven Surefire). A run that
/// failed with no failed case counts as an error of its suite. Each `time` is in seconds, from the microseconds of a
/// run.
pub(super) fn report(ran: &[&Tested]) -> String {
    let mut suites = String::new();
    let (mut totals, mut time) = ([0; 4], 0);
    for tested in ran {
        let mut suite = String::new();
        escape(&mut suite, &tested.suite(), true);
        let (cases, counts) = testcases(tested, &suite);
        let attributes = attributes(counts, tested.duration);
        writeln!(
            suites,
            "  <testsuite name=\"{suite}\" {attributes}>\n{cases}  </testsuite>"
        )
        .unwrap_or_default();
        for (total, count) in totals.iter_mut().zip(counts) {
            *total += count;
        }
        time += tested.duration;
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites name=\"{} test\" {}>\n{suites}</testsuites>\n",
        crate::PROGRAM,
        attributes(totals, time)
    )
}

/// The `testcase` of each case of `tested` that is not filtered, in the suite `suite`. A failed case holds the status
/// of its process, then its output: that of its own process when it ran alone, else that of its run when the run has
/// one case. Its properties name the origin of a reused pass (`sr.reused`) and the seed of its entropy (`sr.seed`).
/// Its `time` comes from the same process. CI services split tests by it, so a reused pass has the time of the run that
/// passed. A case that shares its process has no time. Then the counts of cases, failures, errors, and skipped cases.
fn testcases(tested: &Tested, suite: &str) -> (String, [usize; 4]) {
    let (mut cases, mut counts) = (String::new(), [0; 4]);
    let one = tested.cases.len() == 1;
    for (case, alone) in tested.reports() {
        if case.outcome == Case::Filtered {
            continue;
        }
        counts[0] += 1;
        cases.push_str("    <testcase name=\"");
        escape(&mut cases, case.name, true);
        write!(cases, "\" classname=\"{suite}\"").unwrap_or_default();
        let micros = match (alone, case.origin) {
            (Some(alone), _) => alone.duration,
            (None, Some(origin)) if one || tested.each_alone() => origin.micros,
            (None, None) if one && matches!(case.outcome, Case::Passed | Case::Failed) => tested.granted,
            _ => 0,
        };
        if micros > 0 {
            write!(cases, " time=\"{}\"", seconds(micros)).unwrap_or_default();
        }
        let flaky = (case.outcome == Case::Passed && case.origin.is_none())
            .then(|| tested.flaky.iter().find(|(name, ..)| name == case.name))
            .flatten();
        if case.outcome == Case::Passed && flaky.is_none() && case.origin.is_none() && case.seed.is_none() {
            cases.push_str("/>\n");
            continue;
        }
        cases.push('>');
        if case.origin.is_some() || case.seed.is_some() {
            cases.push_str("\n      <properties>");
            if let Some(origin) = case.origin {
                write!(cases, "<property name=\"sr.reused\" value=\"{}\"/>", origin.source()).unwrap_or_default();
            }
            if let Some(seed) = case.seed {
                write!(cases, "<property name=\"sr.seed\" value=\"{seed:016x}\"/>").unwrap_or_default();
            }
            cases.push_str("</properties>");
        }
        match case.outcome {
            Case::Passed if let Some((_, attempt, attempts)) = flaky => {
                write!(
                    cases,
                    "\n      <flakyFailure message=\"failed, then passed on attempt {attempt} of {attempts}\"/>"
                )
                .unwrap_or_default();
            }
            Case::Failed => {
                counts[1] += 1;
                cases.push_str("\n      <failure message=\"");
                let status = alone.map_or(&tested.status, |alone| &alone.status);
                escape(&mut cases, &super::plan::status(status), true);
                cases.push_str("\"/>");
                if let Some(alone) = alone {
                    outputs(&mut cases, [&alone.stdout, &alone.stderr]);
                } else if one {
                    outputs(&mut cases, [&tested.stdout, &tested.stderr]);
                }
            }
            Case::Omitted => {
                counts[3] += 1;
                cases.push_str("\n      <skipped message=\"observed inputs are unchanged\"/>");
            }
            Case::Ignored | Case::Unstarted => {
                counts[3] += 1;
                cases.push_str(if case.outcome == Case::Ignored {
                    "\n      <skipped/>"
                } else {
                    "\n      <skipped message=\"it did not start after the first failure\"/>"
                });
            }
            _ => {}
        }
        cases.push_str("\n    </testcase>\n");
    }
    counts[2] = usize::from(counts[1] == 0 && tested.process_failed());
    (cases, counts)
}

/// The counts of cases, failures, errors, and skipped cases, then the seconds of `micros`.
fn attributes([tests, failures, errors, skipped]: [usize; 4], micros: u64) -> String {
    let time = seconds(micros);
    format!("tests=\"{tests}\" failures=\"{failures}\" errors=\"{errors}\" skipped=\"{skipped}\" time=\"{time}\"")
}

fn seconds(micros: u64) -> String {
    format!("{}.{:03}", micros / 1_000_000, micros / 1_000 % 1_000)
}

/// The `system-out` and `system-err` elements of the output `[stdout, stderr]` of a process, each on a line of its own
/// after the line before. A stream with no blob, or whose blob does not read, has no element. Each output loses its
/// SGR sequences, as the output of a terminal holds them.
fn outputs(elements: &mut String, output: [&Option<Blob>; 2]) {
    for (element, blob) in ["system-out", "system-err"].into_iter().zip(output) {
        let Some(bytes) = blob.as_ref().and_then(|blob| std::fs::read(&blob.path).ok()) else {
            continue;
        };
        let text = super::render::uncolored(&String::from_utf8_lossy(&bytes));
        write!(elements, "\n      <{element}>").unwrap_or_default();
        escape(elements, &text, false);
        write!(elements, "</{element}>").unwrap_or_default();
    }
}

/// `text` as XML: the value of an attribute, or with `attribute` false the text of an element, which keeps each tab
/// and line feed. XML 1.0 holds no other control character, so each one becomes U+FFFD.
fn escape(out: &mut String, text: &str, attribute: bool) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' if !attribute => out.push(c),
            '\t' | '\n' | '\r' => write!(out, "&#{};", u32::from(c)).unwrap_or_default(),
            c if c.is_control() => out.push('\u{FFFD}'),
            c => out.push(c),
        }
    }
}
