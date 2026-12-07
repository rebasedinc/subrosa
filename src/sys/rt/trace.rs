//! Chrome traces of queries, offloaded jobs, and processes.
//!
//! Disabled tracing is one branch on an absent trace. It formats and allocates nothing.
//! Enabled tracing formats each record into a fixed 1 MiB buffer under the trace class. A full buffer goes to
//! the file. A write error or the 256 MiB file limit stops the trace. The command keeps its result.

use std::{
    cell::Cell,
    fs::File,
    io::{self, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use super::{Charge, Context, Mutex};
use crate::format::json::Writer;

/// Trace bytes kept in memory before a write.
pub(super) const BUFFER: usize = 1024 * 1024;
/// The largest trace file.
const FILE: u64 = 256 * 1024 * 1024;

/// One trace file and its buffer.
#[derive(Debug)]
pub(crate) struct Trace {
    started: Instant,
    pid: u32,
    out: Mutex<Out>,
}

#[derive(Debug)]
struct Out {
    /// Absent after the trace ends or stops.
    file: Option<File>,
    buffer: Vec<u8, Charge>,
    written: u64,
    records: u64,
    /// Thread lanes that already have a name record.
    named: Vec<u64>,
    /// The lanes of [`Trace::span_at`], by name.
    lanes: Vec<(String, u64)>,
    stopped: Option<io::Error>,
}

/// The source of lane numbers: one for each thread that records, and one for each process.
static LANES: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// The lane of this thread, or 0 before its first record.
    static LANE: Cell<u64> = const { Cell::new(0) };
}

impl Context {
    /// Starts a Chrome trace into `path`. A root has at most one trace.
    ///
    /// # Errors
    ///
    /// A trace already runs, the file cannot be created, or the trace class refuses the buffer.
    pub fn start_trace(&self, path: &Path) -> io::Result<()> {
        let mut buffer = self.tracing.vec(BUFFER)?;
        buffer.push(b'[');
        let trace = Trace {
            started: Instant::now(),
            pid: std::process::id(),
            out: Mutex::new(Out {
                file: Some(File::create(path)?),
                buffer,
                written: 0,
                records: 0,
                named: Vec::new(),
                lanes: Vec::new(),
                stopped: None,
            }),
        };
        let name = trace.metadata("process_name", 0, crate::PROGRAM);
        trace.out.lock().push(&name);
        self.trace
            .set(Arc::new(trace))
            .map_err(|_| io::Error::new(io::ErrorKind::AlreadyExists, "a trace already runs"))
    }

    /// Writes the rest of the trace and closes its file. Returns why the trace stopped early, if it did.
    pub fn end_trace(&self) -> Option<io::Error> {
        let mut out = self.trace.get()?.out.lock();
        out.append(b"\n]\n");
        out.flush();
        out.file = None;
        out.stopped.take()
    }

    pub(crate) fn trace(&self) -> Option<&Arc<Trace>> {
        self.trace.get()
    }
}

impl Trace {
    /// Nanoseconds since the trace started.
    pub(crate) fn now(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    /// Records a span on the lane of this thread that started at `start` and ends now.
    /// The first span of a lane also names the lane after its thread.
    pub(crate) fn span(&self, category: &str, name: &str, start: u64, args: impl FnOnce(&mut Writer)) {
        let lane = LANE.with(|lane| {
            if lane.get() == 0 {
                lane.set(LANES.fetch_add(1, Ordering::Relaxed));
            }
            lane.get()
        });
        let span = self.complete(lane, (category, name), (start, self.now()), args);
        let mut out = self.out.lock();
        if !out.named.contains(&lane) {
            out.named.push(lane);
            let thread = std::thread::current();
            out.push(&self.metadata("thread_name", lane, thread.name().unwrap_or("thread")));
        }
        out.push(&span);
    }

    /// Records a span on a lane of its own, named after the span, for work that overlaps the spans of its thread.
    pub(crate) fn span_alone(&self, category: &str, name: &str, start: u64, args: impl FnOnce(&mut Writer)) {
        let lane = LANES.fetch_add(1, Ordering::Relaxed);
        let span = self.complete(lane, (category, name), (start, self.now()), args);
        let mut out = self.out.lock();
        out.push(&self.metadata("thread_name", lane, name));
        out.push(&span);
    }

    /// Records a span on `lane`, from `start` to `end`, in microseconds after `origin`. Represents a logged span, not
    /// thread work. The first span of a lane also names it.
    pub(crate) fn span_at(
        &self,
        lane: &str,
        (category, name): (&str, &str),
        origin: Instant,
        (start, end): (u64, u64),
        args: impl FnOnce(&mut Writer),
    ) {
        let base = u64::try_from(origin.saturating_duration_since(self.started).as_nanos()).unwrap_or(u64::MAX);
        let at = |micros: u64| base.saturating_add(micros.saturating_mul(1000));
        let mut out = self.out.lock();
        let id = match out.lanes.iter().find(|(named, _)| named == lane) {
            Some(&(_, id)) => id,
            None => {
                let id = LANES.fetch_add(1, Ordering::Relaxed);
                out.lanes.push((lane.to_owned(), id));
                out.push(&self.metadata("thread_name", id, lane));
                id
            }
        };
        out.push(&self.complete(id, (category, name), (at(start), at(end)), args));
    }

    /// A complete event on `lane` from `start` to `end`, in nanoseconds since the trace started. Times in the record are
    /// microseconds with nanosecond fractions.
    fn complete(
        &self,
        lane: u64,
        (category, name): (&str, &str),
        (start, end): (u64, u64),
        args: impl FnOnce(&mut Writer),
    ) -> String {
        let mut w = Writer::new();
        w.object_start();
        for (key, value) in [("name", name), ("cat", category), ("ph", "X")] {
            w.key(key);
            w.string(value);
        }
        for (key, nanos) in [("ts", start), ("dur", end.saturating_sub(start))] {
            w.key(key);
            w.f64(nanos as f64 / 1000.0).expect("a time is finite");
        }
        for (key, value) in [("pid", self.pid.into()), ("tid", lane)] {
            w.key(key);
            w.u64(value);
        }
        w.key("args");
        w.object_start();
        args(&mut w);
        w.object_end();
        w.object_end();
        w.finish()
    }

    /// A metadata event: `kind` gives `lane`, or the process, its `name`.
    fn metadata(&self, kind: &str, lane: u64, name: &str) -> String {
        let mut w = Writer::new();
        w.object_start();
        for (key, value) in [("name", kind), ("ph", "M")] {
            w.key(key);
            w.string(value);
        }
        for (key, value) in [("pid", self.pid.into()), ("tid", lane)] {
            w.key(key);
            w.u64(value);
        }
        w.key("args");
        w.object_start();
        w.key("name");
        w.string(name);
        w.object_end();
        w.object_end();
        w.finish()
    }
}

/// Runs `work` on this thread, as a job span when a trace runs.
pub(super) fn job<T>(trace: Option<&Trace>, name: &str, work: impl FnOnce() -> T) -> T {
    let Some(trace) = trace else {
        return work();
    };
    let start = trace.now();
    let value = work();
    trace.span("job", name, start, |_| {});
    value
}

impl Out {
    /// Keeps one record, after the separator that it needs.
    fn push(&mut self, record: &str) {
        let separator: &[u8] = if self.records == 0 { b"\n" } else { b",\n" };
        self.records += 1;
        self.append(separator);
        self.append(record.as_bytes());
    }

    /// Keeps `bytes` in the buffer. A full buffer goes to the file first.
    fn append(&mut self, bytes: &[u8]) {
        if self.buffer.len() + bytes.len() > BUFFER {
            self.flush();
        }
        if bytes.len() > BUFFER {
            self.stop(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "a trace record exceeds the 1 MiB buffer",
            ));
        }
        if self.file.is_some() {
            self.buffer.extend_from_slice(bytes);
        }
    }

    fn flush(&mut self) {
        let Some(file) = &mut self.file else {
            return;
        };
        let size = self.buffer.len() as u64;
        let written = if self.written + size > FILE {
            Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "the trace file reached its 256 MiB limit",
            ))
        } else {
            file.write_all(&self.buffer)
        };
        self.written += size;
        self.buffer.clear();
        if let Err(error) = written {
            self.stop(error);
        }
    }

    fn stop(&mut self, error: io::Error) {
        self.file = None;
        self.stopped.get_or_insert(error);
    }
}
