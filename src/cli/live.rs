//! The live line: progress on a terminal, drawn by its own thread, with the program status of
//! the operation. The same thread writes each diagnostic of rustc as it comes. And the stream of the JSON event and
//! diagnostic records of a build, written by its own thread.
//!
//! A slow or stopped terminal, or a slow reader of stdout, blocks only its thread. The work and its cleanup go on. The
//! command waits for the thread only when it ends.

use std::{
    fmt::Write as _,
    io::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use super::{
    Environment, Format, records, render,
    term::{ERASE_LINE, Style, char_width, duration, status},
};
use crate::{
    diagnostic::Diagnostic,
    engine::Counts,
    exec::{Ended, Feed, Header},
    format::{
        events::{Event, Kind, Wait},
        json::Writer,
    },
    model::hash::FastMap,
    ops::query::reuse,
};

/// Time between redraws.
const FRAME: Duration = Duration::from_millis(100);
/// Work that ends sooner never shows a live line.
const DELAY: Duration = Duration::from_millis(250);
/// With no live line, a machine admission wait this long gets one warning for each reason.
const NOTICE: Duration = Duration::from_secs(5);

/// Whether a program status report with the state `working` went out, so the last report of this process must follow it.
pub(super) static WORKING: AtomicBool = AtomicBool::new(false);
/// The delay before the first plain progress line, and the least time between later lines.
const FIRST_CHECKPOINT: Duration = Duration::from_secs(5);
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(30);
const PUBLISHING_DOCS: &str = "Publishing documentation";

/// The line of a test that ended: its outcome, the time of its processes when it ran in a process of its own, its run
/// unit, and its name.
fn tested(test: &Ended) -> String {
    let time = test.micros.map(|micros| duration(Duration::from_micros(micros)));
    format!(
        "{:>9} {:>7} {} {}\n",
        test.outcome,
        time.unwrap_or_default(),
        test.suite,
        test.name
    )
}

/// A running live line. Dropping it erases the line and joins the thread.
#[derive(Debug)]
pub(super) struct Live {
    done: Arc<AtomicBool>,
    feed: Option<Arc<Feed>>,
    thread: Option<JoinHandle<()>>,
}

impl Live {
    /// Shows `verb` and the counts until the line drops, when stderr is a terminal. With `feed`, it shows the actions of
    /// a build once they come: how many ended, and the crate of each one that runs. It writes each diagnostic of `feed`
    /// as it comes, also when stderr is not a terminal. Plain progress reports counts and documentation publication
    /// during slow commands. It warns of a long machine admission wait. `None` when its thread cannot start.
    pub(super) fn start(
        verb: &'static str,
        counts: Arc<Counts>,
        (environment, format): (Environment, Format),
        feed: Option<Arc<Feed>>,
    ) -> Option<Self> {
        if environment.cases
            && let Some(reader) = feed.as_ref().filter(|feed| !feed.json)
        {
            reader.stream_cases();
        }
        let done = Arc::new(AtomicBool::new(false));
        let (stop, reader) = (Arc::clone(&done), feed.clone());
        let started = environment.started();
        let thread = thread::Builder::new()
            .name("sr-live".to_owned())
            .spawn(move || {
                let (mut drawn, mut sent) = (false, None);
                let mut seen = Seen::default();
                let mut next_checkpoint = started + FIRST_CHECKPOINT;
                let mut last_checkpoint = String::new();
                let (mut rendered, mut ended) = (Vec::new(), Vec::new());
                let mut noticed = [false; 4];
                let mut toolchain = (0, 0);
                loop {
                    // The stop comes after the last diagnostic. So when the stop is read first, the drain after it
                    // takes each diagnostic. With no feed, nothing remains to drain after the stop, and the unpark of
                    // the stop can wake an earlier wait.
                    let stopped = stop.load(Ordering::Acquire);
                    match &reader {
                        Some(feed) => feed.diagnostics(&mut rendered, FRAME),
                        None if !stopped => thread::park_timeout(FRAME),
                        None => {}
                    }
                    let completed_tests = reader.as_ref().map_or(0, |feed| feed.tests(&mut ended));
                    if format == Format::Human {
                        let ready = counts.installed.load(Ordering::Acquire);
                        let total = counts.installing.load(Ordering::Relaxed);
                        if (ready, total) != toolchain {
                            let erase = if drawn { ERASE_LINE } else { "" };
                            super::emit(
                                &mut io::stderr(),
                                format!("{erase}Installing Rust toolchain · {ready}/{total} components installed\n")
                                    .as_bytes(),
                            );
                            drawn = false;
                            toolchain = (ready, total);
                        }
                    }
                    if !rendered.is_empty() || !ended.is_empty() {
                        let mut text = String::from(if drawn { ERASE_LINE } else { "" });
                        let root = reader.as_deref().and_then(Feed::root);
                        for given in rendered.drain(..).filter(|given| !given.repeat) {
                            text.push_str(&super::reported(&given, root, environment));
                        }
                        for test in ended.drain(..) {
                            text.push_str(&tested(&test));
                        }
                        if io::stderr().write_all(text.as_bytes()).is_ok() {
                            drawn = false;
                        }
                    }
                    if stopped {
                        break;
                    }
                    if !environment.live {
                        notice(&mut noticed, (environment, format));
                    }
                    let header = reader.as_deref().and_then(|feed| seen.take(feed));
                    let now = Instant::now();
                    let publishing = reader
                        .as_ref()
                        .is_some_and(|feed| feed.publishing_docs.load(Ordering::Relaxed) != 0);
                    let repeating = (reader.as_ref().map(|feed| feed.repeating.load(Ordering::Relaxed)))
                        .filter(|&units| units > 0)
                        .map(|units| format!("Verifying {}", super::term::count(units, "reused unit")));
                    let new_phase =
                        publishing && last_checkpoint != PUBLISHING_DOCS && now - started >= FIRST_CHECKPOINT;
                    if environment.plain_progress && (now >= next_checkpoint || new_phase) {
                        next_checkpoint = now + CHECKPOINT_INTERVAL;
                        let detail = if publishing {
                            PUBLISHING_DOCS.to_owned()
                        } else if let Some(repeating) = repeating.clone() {
                            repeating
                        } else if completed_tests > 0 {
                            format!("{} completed", super::term::count(completed_tests, "test"))
                        } else if let Some(header) = header {
                            format!("{} of {} actions completed", seen.ended, header.crates.len())
                        } else {
                            format!("{} checked · {} read", counts.statted(), counts.read())
                        };
                        if detail != last_checkpoint {
                            let mut line = String::new();
                            super::term::outcome(
                                &mut line,
                                environment.check.unwrap_or(verb),
                                "running",
                                now - started,
                                &detail,
                            );
                            super::emit(&mut io::stderr(), line.as_bytes());
                            last_checkpoint = detail;
                        }
                    }
                    if environment.live && now - started >= DELAY {
                        let line = || match (completed_tests, header) {
                            (0, Some(_)) if publishing && seen.running.is_empty() => PUBLISHING_DOCS.to_owned(),
                            (0, Some(header)) => seen.line(verb, header),
                            (0, None) => counted(verb, &counts, now - started),
                            (n, _) => format!("{verb}  {} completed", super::term::count(n, "test")),
                        };
                        let mut text = repeating.unwrap_or_else(line);
                        if header.is_none() {
                            for wait in crate::sys::rt::waiting() {
                                write!(text, " · {} waiting for {}", wait.count, wait.reason.name())
                                    .unwrap_or_default();
                            }
                        }
                        let mut frame = ERASE_LINE.to_owned();
                        let style = Style {
                            color: environment.stderr_color,
                        };
                        let text = cut(&text, environment.width);
                        if environment.accent
                            && let Some(rest) = text.strip_prefix(verb)
                        {
                            style.push(&mut frame, super::term::Paint::Accent, verb);
                            frame.push_str(rest);
                        } else {
                            style.push(&mut frame, super::term::Paint::Bold, &text);
                        }
                        let progress = header
                            .filter(|_| completed_tests == 0)
                            .and_then(|header| seen.progress(header));
                        let report = sent != Some(progress);
                        if report {
                            frame.push_str(&status("working", progress, verb));
                        }
                        if io::stderr().write_all(frame.as_bytes()).is_ok() {
                            drawn = true;
                            if report {
                                sent = Some(progress);
                                WORKING.store(true, Ordering::Release);
                            }
                        }
                    }
                }
                if drawn {
                    super::emit(&mut io::stderr(), ERASE_LINE.as_bytes());
                }
            })
            .ok()?;
        Some(Self {
            done,
            feed,
            thread: Some(thread),
        })
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(feed) = &self.feed {
            feed.end();
        }
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            // The progress thread has no result for the command to use.
            drop(thread.join());
        }
    }
}

/// What the live line saw of a build: how many actions ended, their weight, each action that runs, and the last
/// progress of each one that gave one.
#[derive(Debug, Default)]
struct Seen {
    records: Vec<(u64, Event)>,
    ended: usize,
    weight: u64,
    running: Vec<u32>,
    waiting: Vec<Option<Wait>>,
    status: FastMap<u32, String>,
}

impl Seen {
    /// Takes the records and the progress of `feed`. Returns its header, once the build has one.
    fn take<'f>(&mut self, feed: &'f Feed) -> Option<&'f Header> {
        feed.take(&mut self.records, false);
        feed.progressed(&mut self.status);
        let header = feed.header.get()?;
        self.waiting.resize(header.crates.len(), None);
        for (_, event) in self.records.drain(..) {
            match event.kind {
                Kind::Start => {
                    self.running.push(event.action);
                    self.waiting[event.action as usize] = None;
                }
                Kind::End(..) => {
                    self.ended += 1;
                    self.running.retain(|&action| action != event.action);
                    self.status.remove(&event.action);
                    self.waiting[event.action as usize] = None;
                    let weights = header.weights.as_deref().unwrap_or_default();
                    self.weight += weights.get(event.action as usize).copied().unwrap_or_default();
                }
                Kind::Wait(reason) => {
                    self.running.retain(|&action| action != event.action);
                    self.waiting[event.action as usize] = Some(reason);
                }
                Kind::Metadata => {}
            }
        }
        Some(header)
    }

    /// `Building  37/214  engine, parser, cli`: the actions that ended, of each action, and the crate of each action
    /// that runs, with its progress when it gave one: `Fuzzing  15/16  parse (81920 runs · cov 1234 · …)`.
    fn line(&self, verb: &str, header: &Header) -> String {
        let mut line = format!("{verb}  {}/{}  ", self.ended, header.crates.len());
        let start = line.len();
        for (at, &action) in self.running.iter().enumerate() {
            let separator = if at == 0 { "" } else { ", " };
            let krate = &header.crates[action as usize];
            match self.status.get(&action) {
                Some(status) => write!(line, "{separator}{krate} ({status})"),
                None => write!(line, "{separator}{krate}"),
            }
            .unwrap_or_default();
        }
        for reason in [
            Wait::Memory,
            Wait::Pressure,
            Wait::Exclusive,
            Wait::Cpu,
            Wait::Token,
            Wait::Claim,
            Wait::Producer,
            Wait::Lane,
        ] {
            let count = self.waiting.iter().filter(|&&wait| wait == Some(reason)).count();
            if count > 0 {
                if line.len() > start {
                    line.push_str(", ");
                }
                write!(line, "{count} waiting for {}", reason.reason()).unwrap_or_default();
            }
        }
        line.truncate(line.trim_end().len());
        line
    }

    /// The whole percent of the weight of the actions that ended, with recorded durations.
    fn progress(&self, header: &Header) -> Option<u64> {
        let total: u64 = header.weights.as_ref()?.iter().sum();
        Some(self.weight * 100 / total.max(1))
    }
}

/// Warns once for each reason that continuously holds work for [`NOTICE`] (SR5029).
fn notice(noticed: &mut [bool; 4], (environment, format): (Environment, Format)) {
    let mut holders = None;
    for wait in crate::sys::rt::waiting() {
        if wait.since.elapsed() >= NOTICE && !std::mem::replace(&mut noticed[wait.reason.index()], true) {
            let holders = holders.get_or_insert_with(crate::sys::rt::holders);
            let warning = Diagnostic::warning(
                "SR5029",
                format!("work waits for machine admission: {}", wait.reason.name()),
            )
            .note(format!("{} waiting", wait.count));
            let warning = match wait.memory {
                Some(decision) => warning.note(format!(
                    "one waiting request asked for {} bytes with {} bytes available at its scheduling decision",
                    decision.requested, decision.available
                )),
                None => warning,
            };
            let warning = (holders.iter().take(HOLDERS)).fold(warning, |warning, holder| warning.note(held(holder)));
            let warning = match holders.len().checked_sub(HOLDERS) {
                Some(more @ 1..) => warning.note(format!("{more} more processes hold CPU slots")),
                _ => warning,
            };
            let warning = warning.help("subrosa continues when other work on this machine returns the capacity");
            warn(&warning, environment, format);
        }
    }
}

/// Writes `warning`, the warning of a wait, at once. For people, it goes to stderr in human text, or as its workflow
/// command in GitHub Actions. On a terminal, it erases the live line first, and the thread of the line draws it again
/// below the warning. In JSON mode, it is its `waiting` record on stdout ([`records::waiting`]), in one write, so it
/// stays whole beside the records of another thread.
pub(super) fn warn(warning: &Diagnostic, environment: Environment, format: Format) {
    if format == Format::Json {
        // A write that fails means that stdout has no reader, and the record has no other place to go.
        super::emit(&mut io::stdout().lock(), records::waiting(warning).as_bytes());
        return;
    }
    let text = match environment.github {
        Some(github) => github.diagnostic(warning),
        None => render::human(
            warning,
            Style {
                color: environment.stderr_color,
            },
        ),
    };
    let erase = if environment.live { ERASE_LINE } else { "" };
    // A write that fails means that stderr is closed, and the warning has no other place to go.
    super::emit(&mut io::stderr(), format!("{erase}{text}").as_bytes());
}

/// The most holders of the machine that one SR5029 names.
const HOLDERS: usize = 3;

/// The note of SR5029 that names `holder`: its process, what it holds, its command, and its directory.
fn held(holder: &crate::sys::rt::Holder) -> String {
    let slots = match holder.slots {
        1 => "1 CPU slot".to_owned(),
        slots => format!("{slots} CPU slots"),
    };
    let owner = if holder.process == crate::sys::process::caller() {
        " (this command)"
    } else {
        ""
    };
    format!(
        "process {}{owner} holds {slots} and {}: `{}` in `{}`",
        holder.process,
        crate::diagnostic::bytes(holder.bytes),
        holder.command,
        holder.dir.display()
    )
}

fn counted(verb: &str, counts: &Counts, elapsed: Duration) -> String {
    format!(
        "{verb}  {} checked · {} read · {}",
        counts.statted(),
        counts.read(),
        duration(elapsed)
    )
}

/// `text`, cut to `width` display columns.
fn cut(text: &str, width: usize) -> String {
    let mut used = 0;
    text.chars()
        .take_while(|&c| {
            used += char_width(c);
            used <= width
        })
        .collect()
}

/// The thread that writes the JSON record of each event and diagnostic of a build to stdout. Dropping it ends the feed,
/// then joins the thread, which writes each record that remains. When the thread cannot start, the drop writes each
/// record.
#[derive(Debug)]
pub(super) struct Stream {
    feed: Arc<Feed>,
    thread: Option<JoinHandle<()>>,
}

impl Stream {
    /// Writes the records of `feed` until it ends.
    pub(super) fn start(feed: Arc<Feed>) -> Self {
        feed.stream_cases();
        let reader = Arc::clone(&feed);
        let thread = thread::Builder::new()
            .name("sr-events".to_owned())
            .spawn(move || write(&reader))
            .ok();
        Self { feed, thread }
    }
}

/// Writes the JSON record of each event and of each diagnostic of `feed` to stdout, until the feed ends. Each
/// diagnostic of each unit has a record, also one that an earlier unit gave.
fn write(feed: &Feed) {
    let (mut batch, mut diagnostics, mut starts) = (Vec::new(), Vec::new(), None);
    let mut head = Vec::new();
    let (mut suites, mut line, mut groups) = (Vec::new(), Writer::new(), reuse::Summary::default());
    loop {
        let ended = feed.take(&mut batch, true);
        feed.diagnostics(&mut diagnostics, Duration::ZERO);
        feed.suites(&mut head, &mut suites);
        let mut out = io::stdout().lock();
        if let Some(header) = feed.header.get() {
            // The record of the actions comes first, so a stream names each action that it does not end.
            let starts = starts.get_or_insert_with(|| {
                super::emit(&mut out, records::actions(header).as_bytes());
                vec![0; header.crates.len()]
            });
            // A diagnostic of an action comes before its end, so it goes before the events that came with it.
            for given in diagnostics.drain(..) {
                super::emit(&mut out, records::diagnostic(header, &given).as_bytes());
            }
            super::emit(&mut out, events(header, batch.drain(..), starts).as_bytes());
        }
        let early = head.iter().map(|one| {
            let (package, krate, kind) = &*one.unit;
            ((package.as_str(), krate.as_str(), *kind), one.report(), one.verifying)
        });
        let rest = suites.iter().flat_map(|(tested, verifying, streamed)| {
            let unit = (tested.package.as_str(), tested.shown(), tested.kind);
            tested
                .reports()
                .skip(*streamed)
                .map(move |(case, alone)| (unit, (case, alone.map(Into::into)), *verifying))
        });
        for (unit, (case, alone), verifying) in early.chain(rest) {
            // The summary assigns environment group IDs in the same plan order.
            if case.decision.changes.is_some() {
                groups.add(&case);
            }
            if records::line(&mut out, &mut line, |w| {
                records::case(w, unit, (case, alone), verifying, &groups)
            })
            .is_err()
            {
                // A closed pipe cannot receive further records. It does not change the test result.
                return;
            }
        }
        head.clear();
        suites.clear();
        // A write failure leaves the result of the build unchanged.
        drop(out.flush());
        if ended {
            break;
        }
    }
}

/// The JSON record of each event of `batch` in the build of `header`. Each one names the attempt of its action: its
/// starts so far in `starts`, from 1. A retry after an out-of-memory kill starts again, so its events and
/// its end name its own attempt.
pub(super) fn events(header: &Header, batch: impl Iterator<Item = (u64, Event)>, starts: &mut [u32]) -> String {
    let mut text = String::new();
    for (sequence, event) in batch {
        let started = &mut starts[event.action as usize];
        if event.kind == Kind::Start {
            *started += 1;
        }
        text.push_str(&records::event(header, (sequence, (*started).max(1)), &event));
    }
    text
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.feed.end();
        match self.thread.take() {
            Some(thread) => drop(thread.join()),
            None => write(&self.feed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::events::End;

    /// Dropping a stream ends its feed and waits until its reader drains the last record.
    /// Catches an omitted end or join. The oracle is the literal event queued before the drop.
    #[test]
    fn a_stream_drop_waits_for_its_reader_to_drain() {
        let feed = Arc::new(Feed::default());
        let reader = Arc::clone(&feed);
        let (send, received) = std::sync::mpsc::channel();
        let thread = thread::spawn(move || {
            let mut events = Vec::new();
            while !reader.take(&mut events, true) {}
            drop(send.send(events));
        });
        let stream = Stream {
            feed: Arc::clone(&feed),
            thread: Some(thread),
        };
        let record = Event {
            at: 7,
            action: 3,
            kind: Kind::End(End::Ran, 11),
        };
        feed.push(record);
        drop(stream);
        let drained = received.try_recv();
        feed.end();
        assert_eq!(drained, Ok(vec![(0, record)]));
    }

    /// Contract: each event record names the attempt of its action, the count of its
    /// starts, from 1, so the second start of a retry and its end name attempt 2. Catches an attempt that counts each
    /// event, and an end that names the first attempt. Oracle: a wait and two starts of `a`, its end, and a start of
    /// `b`, by hand.
    #[test]
    fn each_event_names_the_attempt_of_its_action() {
        let header = Header {
            operation: "1-2-3".to_owned(),
            generation: 1,
            crates: vec!["a".to_owned(), "b".to_owned()],
            weights: None,
            root: std::path::PathBuf::new(),
            store: std::path::PathBuf::new(),
        };
        let event = |action, kind| Event { at: 0, action, kind };
        let batch = [
            event(0, Kind::Wait(Wait::Lane)),
            event(0, Kind::Start),
            event(0, Kind::Start),
            event(0, Kind::End(End::Ran, 5)),
            event(1, Kind::Start),
        ];
        let text = events(&header, (0..).zip(batch), &mut [0, 0]);
        let attempts: Vec<&str> = (text.lines())
            .filter_map(|line| line.split_once("\"attempt\":")?.1.split(',').next())
            .collect();
        assert_eq!(attempts, ["1", "1", "2", "2", "1"]);
    }

    /// Contract: the live line counts ends and names
    /// running actions, each with its last progress after it. It reports completed weight as a whole percent. Catches
    /// a weight that is not summed, a percent in another unit, an action that still shows after its end, and a
    /// progress that shows for another action or not at all. Oracle: by hand, weights 100 and 300 µs. After the end of
    /// `a`, 100 of 400 is 25%, and `b` runs with the last of its two progress texts.
    #[test]
    fn the_live_line_counts_the_weight_of_each_end() {
        let feed = Feed::default();
        feed.header.get_or_init(|| Header {
            operation: "1-2-3".to_owned(),
            generation: 1,
            crates: vec!["a".to_owned(), "b".to_owned()],
            weights: Some(vec![100, 300]),
            root: std::path::PathBuf::new(),
            store: std::path::PathBuf::new(),
        });
        let event = |action, kind| Event { at: 0, action, kind };
        let mut seen = Seen::default();
        for event in [
            event(0, Kind::Start),
            event(0, Kind::End(End::Ran, 90)),
            event(1, Kind::Start),
        ] {
            feed.push(event);
        }
        feed.progress(1, "2 runs".to_owned());
        feed.progress(1, "4 runs · cov 28".to_owned());
        let header = seen.take(&feed).unwrap();
        assert_eq!(
            (seen.line("Building", header), seen.progress(header)),
            ("Building  1/2  b (4 runs · cov 28)".to_owned(), Some(25))
        );
        feed.push(event(1, Kind::End(End::Ran, 290)));
        let header = seen.take(&feed).unwrap();
        assert_eq!(
            (seen.line("Building", header), seen.progress(header)),
            ("Building  2/2".to_owned(), Some(100))
        );
    }
}
