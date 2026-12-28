//! The runs of a fuzz target: its campaign, the replay of its corpus, and the minimization of a crash.

use super::{
    Alone, Blob, Campaign, Case, CaseMemory, Draft, Found, Fuzz, LaunchResult, Minimized, Tested, blobs, ended,
    executed, observed, process_error, timed_out, unnamed,
};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    exec::{Feed, action::Stop, store_error},
    model::hash::FastMap,
    store::{Operation, Store},
    sys::{
        fs::{At as _, Edit},
        process::{self, ProcessSpec, Status},
        rt::{self, Token},
    },
};
use std::io::BufRead;
use std::{
    collections::VecDeque,
    ffi::OsString,
    io::BufReader,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// What a run of `sr fuzz` runs with: the budget of its campaign, its one input, or its minimization,
/// whether its output prints when it passes (`--no-capture`), its package and crate, the directory of the profile below
/// `target/`, the committed corpus from the package when that directory holds an entry, which a campaign reads, and the
/// path of that directory, which one input can name and a merge writes.
pub(super) struct Fuzzing {
    pub(super) fuzz: Fuzz,
    pub(super) shown: bool,
    pub(super) names: (String, String),
    pub(super) target: PathBuf,
    pub(super) corpus: Option<String>,
    pub(super) committed: PathBuf,
}

/// Runs the campaign `fuzzing` of the fuzz crate `tested`, or its one input, or its merge, with `token` until `stop`.
/// The one case of the run, named by the crate, takes the status of the process. Each file that libFuzzer writes below
/// the found directory of a campaign or a merge becomes a blob of the store. A merge fails when it found an input, and
/// else gives the edits of the committed corpus ([`minimized`]). The kept output of a campaign or a merge that passed
/// becomes no blob, unless `--no-capture` prints it. Under `--fail-fast`, a run after a failure does not start, and a
/// run that fails stops each later one.
pub(super) async fn fuzzed(
    (runtime, stop, token, admission): (&rt::Context, &Stop, &Token, CaseMemory<'_>),
    (mut spec, fuzzing): (ProcessSpec, Fuzzing),
    mut tested: Tested,
    (store, operation): (Store, Option<Arc<Operation>>),
    (halt, live): (Option<&AtomicBool>, Option<(&Feed, u32)>),
) -> Tested {
    let halted = halt.is_some_and(|halt| halt.load(Ordering::Relaxed));
    tested.cases = vec![(tested.krate.clone(), Case::Failed)];
    if halted {
        tested.cases[0].1 = Case::Unstarted;
        return tested;
    }
    let Fuzzing {
        fuzz,
        shown,
        names: (package, krate),
        target,
        mut corpus,
        committed,
    } = fuzzing;
    let Some(operation) = operation else {
        let error = std::io::Error::other("the run has no operation of the store");
        tested.status = Err(store_error(&error));
        return tested;
    };
    // A blob of the store that one input names takes a new age, so it stays while a user works on it. An input of the
    // corpus of the crate needs no help to copy it there.
    if let Fuzz::Input(file) = &fuzz {
        let (store, file, corpus) = (store.clone(), file.clone(), committed.clone());
        let checked = move || -> std::io::Result<(PathBuf, bool)> {
            store.renew_blob(&file)?;
            let real = |path: &Path| crate::sys::fs::real(path).ok();
            let committed = real(&file).is_some_and(|file| file.parent() == real(&corpus).as_deref());
            Ok((file, committed))
        };
        match runtime.blocking(0, checked).await {
            Ok(input) => tested.input = Some(input),
            Err(error) => {
                tested.status = Err(store_error(&error));
                return tested;
            }
        }
    }
    // A merge reads the committed corpus before its process starts, so a file that comes later is in no edit. It names
    // the directory to libFuzzer when the directory exists.
    let mut held = None;
    if fuzz == Fuzz::Minimize {
        let (dir, named) = (committed.clone(), tested.named());
        match runtime.blocking(0, move || corpus_files(&dir, &named)).await {
            Ok(files) => {
                corpus = files.is_some().then(|| format!("corpus/{krate}"));
                held = Some(files.unwrap_or_default());
            }
            Err(error) => {
                tested.status = Err(error);
                return tested;
            }
        }
    }
    let dirs = match arguments(
        runtime,
        &mut spec,
        (fuzz, corpus),
        (&operation, &target, &package, &krate),
    )
    .await
    {
        Ok(dirs) => dirs,
        Err(error) => {
            tested.status = Err(error);
            return tested;
        }
    };
    // The reader takes the counters of a campaign and its progress for the live line from each line while it runs. A
    // campaign keeps the head and the last [`TAIL`] bytes of each stream, so a long one fills no spool.
    let mut campaign = Campaign::default();
    let read = |line: &[u8]| {
        if let (Some(text), Some((feed, action))) = (campaign.read(line), live) {
            feed.progress(action, text);
        }
    };
    let bounded = dirs.is_some();
    let lease = match admission
        .process((runtime, stop, token), "", &spec.program, false)
        .await
    {
        Ok(lease) => lease,
        Err(status) => {
            tested.status = status;
            return tested;
        }
    };
    let ran = async {
        let child = process::start(runtime, &spec, &lease.0, stop.wait(), read).await?;
        match bounded {
            true => child.tail(TAIL)?.end().await,
            false => child.end().await,
        }
    };
    let result = match ran.await {
        Ok(result) => result,
        Err(error) => {
            tested.status = process_error(&spec.program, &error);
            return tested;
        }
    };
    drop(lease);
    tested.leaked = result.leaked;
    let passed = result.status == Status::Exited(0);
    if !passed && let Some(halt) = halt {
        halt.store(true, Ordering::Relaxed);
    }
    if passed {
        tested.cases[0].1 = Case::Passed;
    }
    let Some((found, out)) = dirs else {
        ended(runtime, &mut tested, result, (store, Some(operation)), None).await;
        return tested;
    };
    let kept = Arc::clone(&operation);
    let blobs = (store.clone(), Some(operation));
    let keep = move || -> std::io::Result<Vec<Found>> {
        let mut files: Vec<(String, PathBuf)> = (std::fs::read_dir(&found).at(&found)?)
            .map(|entry| entry.map(|entry| (entry.file_name().to_string_lossy().into_owned(), entry.path())))
            .collect::<std::io::Result<_>>()
            .at(&found)?;
        files.sort_unstable();
        let mut inputs = Vec::with_capacity(files.len());
        for (name, path) in files.into_iter().filter(|(_, path)| path.is_file()) {
            let (digest, path) = kept.blob(&store, &mut std::fs::File::open(&path).at(&path)?)?;
            let kind = name.rsplit_once('-').map_or(name.as_str(), |(kind, _)| kind).to_owned();
            inputs.push(Found {
                kind,
                blob: Blob { digest, path },
            });
        }
        Ok(inputs)
    };
    let found = match runtime.blocking(0, keep).await {
        Ok(found) => found,
        Err(error) => {
            tested.status = Err(store_error(&error));
            Vec::new()
        }
    };
    let passed = match out.zip(held) {
        // A merge goes on after an input fails in it, and exits with 0. So a merge that found an input fails, and a
        // merge gives the edits of the corpus only when it passed.
        Some((out, held)) => {
            let failed = !found.is_empty();
            if failed {
                tested.cases[0].1 = Case::Failed;
                if let Some(halt) = halt {
                    halt.store(true, Ordering::Relaxed);
                }
            }
            tested.minimized = Some(Minimized {
                found,
                ..Minimized::default()
            });
            if passed && !failed && tested.status.is_ok() {
                match runtime.blocking(0, move || minimized(&out, &committed, held)).await {
                    Ok(done) => tested.minimized = Some(done),
                    Err(error) => tested.status = Err(error),
                }
            }
            passed && !failed
        }
        None => {
            campaign.found = found;
            tested.campaign = Some(campaign);
            passed
        }
    };
    if tested.status.is_err() {
        return tested;
    }
    // The counters came from the lines, and nothing prints the output of a run that passed, so it goes.
    if passed && !shown {
        tested.status = Ok(result.status);
        return tested;
    }
    ended(runtime, &mut tested, result, blobs, None).await;
    tested
}

/// Gives `spec` the arguments of `fuzz` for the fuzz crate `krate` of `package`. `--input` gives only its
/// file (One input). A campaign gives the scratch corpus, the committed corpus `corpus` when it is named, the prefix of
/// each found input, the final stats, and the budget (Campaigns). It makes the found directory below the directory of
/// `operation`, and the scratch corpus: for `--runs` there too, so it starts empty, and for `--seconds` below the
/// directory `target` of the profile. A merge gives `-merge=1`, the prefix, `<out>`, a new directory of the operation,
/// then `corpus` and the scratch corpus of `--seconds` when each is there (Minimization). The prefix keeps each input
/// that fails a merge out of the package. It gives the found directory of a campaign or a merge, and the `<out>` of a
/// merge. A directory below `target/` that it cannot make takes the code of another write there.
async fn arguments(
    runtime: &rt::Context,
    spec: &mut ProcessSpec,
    (fuzz, corpus): (Fuzz, Option<String>),
    (operation, target, package, krate): (&Operation, &Path, &str, &str),
) -> Result<Option<(PathBuf, Option<PathBuf>)>, Diagnostic> {
    let found = operation.dir().join("found").join(package).join(krate);
    let mut prefix = OsString::from("-artifact_prefix=");
    prefix.push(&found);
    prefix.push(std::path::MAIN_SEPARATOR_STR);
    // libFuzzer reads the scratch corpus again each second (`-reload=1`), and runs each file that it has not run. So the
    // clock decides the inputs, and `--runs` turns the reload off (probe of 2026-11-11).
    let scratch = target.join("corpus").join(package).join(krate);
    let (budget, seed, reload, scratch) = match fuzz {
        Fuzz::Runs { runs, seed } => {
            let scratch = operation.dir().join("scratch").join(package).join(krate);
            (format!("-runs={runs}"), Some(seed), Some("-reload=0"), scratch)
        }
        Fuzz::Seconds { seconds, seed } => (format!("-max_total_time={seconds}"), seed, None, scratch),
        Fuzz::Input(file) => {
            spec.args.push(file.into_os_string());
            return Ok(None);
        }
        Fuzz::Minimize => {
            let out = operation.dir().join("merged").join(package).join(krate);
            let (dirs, probe) = ([found.clone(), out.clone()], scratch.clone());
            let made = runtime
                .blocking(0, move || -> std::io::Result<bool> {
                    for dir in dirs {
                        std::fs::create_dir_all(&dir).at(&dir)?;
                    }
                    Ok(probe.is_dir())
                })
                .await;
            let held = made.map_err(|error| store_error(&error))?;
            spec.args
                .extend(["-merge=1".into(), prefix, out.clone().into_os_string()]);
            spec.args.extend(corpus.map(OsString::from));
            spec.args.extend(held.then(|| scratch.into_os_string()));
            return Ok(Some((found, Some(out))));
        }
    };
    let dirs = [found.clone(), scratch.clone()];
    let made = runtime
        .blocking(0, move || -> Result<(), (PathBuf, std::io::Error)> {
            for dir in dirs {
                std::fs::create_dir_all(&dir).at(&dir).map_err(|error| (dir, error))?;
            }
            Ok(())
        })
        .await;
    if let Err((dir, error)) = made {
        return Err(match dir.starts_with(operation.dir()) {
            true => store_error(&error),
            false => Diagnostic::error("SR5013", format!("cannot write a directory below `target/`: {error}")),
        });
    }
    spec.args.push(scratch.into_os_string());
    spec.args.extend(corpus.map(OsString::from));
    spec.args.push(prefix);
    spec.args.push("-print_final_stats=1".into());
    spec.args.push(budget.into());
    spec.args.extend(seed.map(|seed| format!("-seed={seed}").into()));
    spec.args.extend(reload.map(OsString::from));
    Ok(Some((found, None)))
}

/// Each file of a corpus with its bytes, in path order.
type Files = Vec<(PathBuf, Vec<u8>)>;

/// The committed corpus `dir` of the fuzz crate `named` as a merge reads it: each file below
/// it, also a link, with its bytes, in path order. libFuzzer enters each directory below it but one whose name starts
/// with `.`, which it enters only on Windows. `None` when `dir` does not exist. SR0012 for an entry that does not read,
/// and SR5064 for a name that is no UTF-8, as the replay refuses it.
fn corpus_files(dir: &Path, named: &str) -> Result<Option<Files>, Diagnostic> {
    let unread = |path: &Path, error: std::io::Error| {
        Diagnostic::error("SR0012", format!("cannot read `{}`: {error}", path.display()))
    };
    let (mut files, mut dirs) = (Vec::new(), vec![dir.to_path_buf()]);
    while let Some(at) = dirs.pop() {
        let entries = match std::fs::read_dir(&at) {
            Err(error) if at == dir && error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            entries => entries.map_err(|error| unread(&at, error))?,
        };
        for entry in entries {
            let entry = entry.map_err(|error| unread(&at, error))?;
            let (path, name) = (entry.path(), entry.file_name());
            let kind = entry.file_type().map_err(|error| unread(&path, error))?;
            let entered = kind.is_dir() && (cfg!(windows) || !name.as_encoded_bytes().starts_with(b"."));
            if !entered && !kind.is_file() && !kind.is_symlink() {
                continue;
            }
            if name.to_str().is_none() {
                return Err(unnamed(
                    named,
                    &path.strip_prefix(dir).unwrap_or(&path).to_string_lossy(),
                ));
            }
            if entered {
                dirs.push(path);
            } else {
                let bytes = std::fs::read(&path).map_err(|error| unread(&path, error))?;
                files.push((path, bytes));
            }
        }
    }
    files.sort_unstable();
    Ok(Some(files))
}

/// The edits that make the committed corpus `corpus` hold the inputs that a merge copied into `out`.
/// `held` is each file of `corpus` with its bytes, as [`corpus_files`] read them before the merge. The
/// files match by their bytes. A file of `held` whose bytes `out` holds stays, the first in path order of equal bytes.
/// Each other file of `held` goes. Each input of `out` that no file of `held` holds joins `corpus` under the name that
/// libFuzzer gave it, the SHA-1 of its bytes. A file of that name that goes takes those bytes in the same edit. SR5002
/// for `out` that does not read, and SR5045 for a file of that name that stays.
fn minimized(out: &Path, corpus: &Path, held: Files) -> Result<Minimized, Diagnostic> {
    let read = || -> std::io::Result<Files> {
        let mut files = Vec::new();
        for entry in std::fs::read_dir(out).at(out)? {
            let path = entry.at(out)?.path();
            let bytes = std::fs::read(&path).at(&path)?;
            files.push((path, bytes));
        }
        files.sort_unstable();
        Ok(files)
    };
    let merged = read().map_err(|error| store_error(&error))?;
    let inputs = merged.len();
    let mut merged: FastMap<B3, (PathBuf, Vec<u8>)> = (merged.into_iter())
        .map(|(path, bytes)| (B3::of(&bytes), (path, bytes)))
        .collect();
    let (mut edits, mut kept) = (Vec::new(), Vec::new());
    for (path, bytes) in held {
        let base = B3::of(&bytes);
        match merged.remove(&base) {
            Some(_) => kept.push(path),
            None => {
                let edit = Edit {
                    path,
                    base: Some(base),
                    bytes: None,
                };
                edits.push((edit, Some(bytes)));
            }
        }
    }
    // `held` is in path order, so `kept` and the removals are too.
    let removals = edits.len();
    let mut added: Files = merged.into_values().collect();
    added.sort_unstable();
    for (name, bytes) in added {
        let path = corpus.join(name.file_name().unwrap_or_default());
        if kept.binary_search(&path).is_ok() {
            let message = format!(
                "cannot write the corpus file `{}`: the merge keeps it, and also other bytes of its name",
                path.display()
            );
            return Err(Diagnostic::error("SR5045", message).help(
                "rename the file, then run the command again: libFuzzer names an input by the SHA-1 of its bytes",
            ));
        }
        match edits[..removals].binary_search_by(|(edit, _): &(Edit, _)| edit.path.cmp(&path)) {
            Ok(at) => edits[at].0.bytes = Some(bytes),
            Err(_) => {
                let edit = Edit {
                    path,
                    base: None,
                    bytes: Some(bytes),
                };
                edits.push((edit, None));
            }
        }
    }
    Ok(Minimized {
        edits,
        inputs,
        found: Vec::new(),
    })
}

/// The most bytes that a campaign keeps of each stream after its head ([`process::Child::tail`]). The crash report of
/// libFuzzer and of a sanitizer comes last, and a deep stack with a Rust backtrace holds tens of KiB.
/// So the kept bytes of a running campaign take at most 2 × (64 KiB + 256 KiB) = 640 KiB of the capture
/// class.
const TAIL: usize = 256 * 1024;

/// The most bytes of the paths of the inputs of one replay process: below the 32,767 characters of a command line of
/// Windows, with room for the program and the other arguments.
const ARGUMENTS: usize = 32_000;

/// How [`replayed`] runs the inputs of a fuzz crate. `halt` is the flag of `--fail-fast`, `blobs` keeps each output,
/// and `draft` watches each process of a draft.
pub(super) struct Replay<'r> {
    pub(super) spec: &'r ProcessSpec,
    pub(super) draft: Option<&'r Draft>,
    pub(super) retries: u32,
    pub(super) timeout: Option<(u32, String)>,
    pub(super) shown: bool,
    pub(super) halt: Option<&'r AtomicBool>,
    pub(super) blobs: (Store, Option<Arc<Operation>>),
}

/// The exit code of libFuzzer after the timeout of one input (`-timeout_exitcode`, 70 by default).
const TIMED_OUT: i32 = 70;

/// Replays the inputs `chosen` of the fuzz crate `tested` with `token` until `stop`, as `replay` says.
/// Each case is an input of `corpus/<crate>/`, by its path from the package, or the empty input, which is a blob of the
/// store. One process takes the inputs whose paths fill [`ARGUMENTS`], in name order, and [`replay_lines`] gives each its
/// outcome. A new process takes the inputs after one that failed.
///
/// - The timeout of the run reaches libFuzzer as `-timeout`, its alarm for one input. A process that libFuzzer stopped
///   so gives SR5024 to the input that it ran. A batch of `n` inputs gets a deadline of `n + 2` timeouts, which no batch
///   of inputs within the timeout reaches. A deadline after the `Executed` line of the last input gives SR5024 to the
///   process, and each input keeps its outcome.
/// - The input that ends a process keeps its output, when the process failed or the output shows.
/// - Each attempt after the first replays the inputs that failed. An input that passes then is flaky.
/// - With `--fail-fast`, an input that fails on the last attempt stops the replay, and each input that did not run is
///   unstarted. After a process that subrosa stopped, no process starts, and such an input fails.
///
/// The run takes the status of the first input that subrosa stopped, else of the first process that failed. Gives the
/// longest time of a process.
pub(super) async fn replayed(
    (runtime, stop, token, admission): (&rt::Context, &Stop, &Token, CaseMemory<'_>),
    replay: &Replay<'_>,
    tested: &mut Tested,
    chosen: Vec<usize>,
) -> (LaunchResult<()>, Duration) {
    let paths: Vec<OsString> = if tested.inputless {
        match empty(runtime, replay.blobs.clone()).await {
            Ok(file) => vec![file.into_os_string()],
            Err(error) => return (Err(Err(error)), Duration::ZERO),
        }
    } else {
        (tested.cases.iter())
            .map(|(name, _)| format!("corpus/{}/{name}", tested.krate).into())
            .collect()
    };
    let halted = || replay.halt.is_some_and(|halt| halt.load(Ordering::Relaxed));
    let total = replay.retries.saturating_add(1);
    let (mut slowest, mut stopped) = (Duration::ZERO, false);
    let mut inputs = chosen;
    for attempt in 1..=total {
        let mut queue: VecDeque<usize> = inputs.into();
        // An input that runs again gives up the output of its earlier process.
        tested.alone.retain(|alone| !queue.contains(&alone.case));
        while !queue.is_empty() && !stopped && !halted() {
            // Each path counts its bytes, a space, and the two quotes of a path with a space on Windows.
            let (mut batch, mut bytes) = (Vec::new(), 0);
            while let Some(&at) = queue.front() {
                bytes += paths[at].len() + 3;
                if !batch.is_empty() && bytes > ARGUMENTS {
                    break;
                }
                batch.push(at);
                queue.pop_front();
            }
            let mut run = replay.spec.clone();
            if let Some((seconds, _)) = &replay.timeout {
                run.args.push(format!("-timeout={seconds}").into());
                let timeouts = u64::try_from(batch.len()).unwrap_or(u64::MAX).saturating_add(2);
                run.deadline = Some(Duration::from_secs(u64::from(*seconds).saturating_mul(timeouts)));
            }
            run.args.extend(batch.iter().map(|&at| paths[at].clone()));
            let lease = match admission.process((runtime, stop, token), "", &run.program, false).await {
                Ok(lease) => lease,
                Err(status) => return (Err(status), slowest),
            };
            let begun = Instant::now();
            let result = match executed((runtime, stop, &lease.0), &run, (false, replay.draft)).await {
                Ok(result) => result,
                Err(status) => return (Err(status), slowest),
            };
            drop(lease);
            slowest = slowest.max(begun.elapsed());
            (tested.leaked, tested.peak) = (tested.leaked | result.leaked, tested.peak.max(observed(&result)));
            tested.cpu = Some((tested.cpu.unwrap_or(0)).saturating_add(crate::sys::rt::micros(result.cpu)));
            stopped = matches!(result.status, Status::Cancelled | Status::CaptureFailed);
            // The path of the store can be no UTF-8. Its one input then takes the status of the process.
            let given: Vec<&str> = batch.iter().map(|&at| paths[at].to_str().unwrap_or_default()).collect();
            let gave = replay_lines(&given, &result);
            let mut resumed = Vec::new();
            for (&at, &gave) in batch.iter().zip(&gave) {
                match (attempt, gave) {
                    (_, None) => resumed.push(at),
                    (1, Some(case)) => tested.cases[at].1 = case,
                    (_, Some(Case::Passed)) => {
                        tested.cases[at].1 = Case::Passed;
                        tested.flaky.push((tested.cases[at].0.clone(), attempt, total));
                    }
                    (_, Some(_)) => {}
                }
            }
            for &at in resumed.iter().rev() {
                queue.push_front(at);
            }
            if let Some(halt) = replay
                .halt
                .filter(|_| attempt == total && gave.contains(&Some(Case::Failed)))
            {
                halt.store(true, Ordering::Relaxed);
            }
            // The input that ended the process: the last one that got an outcome.
            let last = (batch.iter().zip(&gave)).rev().find(|(_, gave)| gave.is_some());
            if let Some((&at, &outcome)) = last.filter(|_| result.status != Status::Exited(0) || replay.shown) {
                // A deadline after the `Executed` line of the last input stopped the process, not an input.
                let lingered =
                    result.status == Status::Deadline && batch.last() == Some(&at) && outcome == Some(Case::Passed);
                let mut alone = ended_with(runtime, replay, tested, (at, result), begun.elapsed()).await;
                if let Some((seconds, table)) = replay.timeout.as_ref().filter(|_| lingered) {
                    let stopped = "subrosa stopped the process, which did not end after its last input";
                    alone.status = Err(timed_out(&tested.named(), (*seconds, ""), table, stopped));
                }
                tested.alone.push(alone);
            }
        }
        if attempt == 1 {
            let unrun = if halted() && !stopped {
                Case::Unstarted
            } else {
                Case::Failed
            };
            for at in queue {
                tested.cases[at].1 = unrun;
            }
        }
        inputs = (0..tested.cases.len())
            .filter(|&at| tested.cases[at].1 == Case::Failed)
            .collect();
        if inputs.is_empty() || stopped || halted() {
            break;
        }
    }
    tested.alone.sort_unstable_by_key(|alone| alone.case);
    let failed = |status: &Result<Status, Diagnostic>| !matches!(status, Ok(Status::Exited(0)));
    let first = (tested.alone.iter())
        .find(|alone| matches!(alone.status, Ok(Status::Cancelled | Status::CaptureFailed)))
        .or_else(|| tested.alone.iter().find(|alone| failed(&alone.status)));
    tested.status = first.map_or(Ok(Status::Exited(0)), |alone| alone.status.clone());
    (Ok(()), slowest)
}

/// The file of the empty input: a blob, so no run leaves a file in the package. Every libFuzzer campaign starts with this
/// input.
async fn empty(
    runtime: &rt::Context,
    (store, operation): (Store, Option<Arc<Operation>>),
) -> Result<PathBuf, Diagnostic> {
    let write = move || {
        let operation = operation.ok_or_else(|| std::io::Error::other("the run has no operation of the store"))?;
        operation.blob(&store, &mut std::io::empty())
    };
    let blob = runtime.blocking(0, write).await;
    blob.map(|(_, file)| file).map_err(|error| store_error(&error))
}

/// What the input at `at` of the replay `tested` gave in the process `result` that ended with it, which ran for
/// `duration`. A process that libFuzzer stopped at the timeout of one input, or that subrosa stopped at the deadline of
/// its batch, gives SR5024. Its output becomes blobs of the store.
async fn ended_with(
    runtime: &rt::Context,
    replay: &Replay<'_>,
    tested: &Tested,
    (at, result): (usize, process::ProcessResult),
    duration: Duration,
) -> Alone {
    let timed = |stopped: &str| {
        let (seconds, table) = replay.timeout.as_ref()?;
        Some(timed_out(&tested.case(at), (*seconds, ""), table, stopped))
    };
    let timed = match result.status {
        Status::Exited(TIMED_OUT) => timed("libFuzzer stopped the process, and the input failed"),
        Status::Deadline => timed("subrosa stopped the process, and the input failed"),
        _ => None,
    };
    let (status, peak) = (timed.map_or(Ok(result.status), Err), observed(&result));
    let (status, [stdout, stderr]) = match blobs(runtime, result, replay.blobs.clone()).await {
        Ok(output) => (status, output),
        Err(error) => (Err(error), [None, None]),
    };
    Alone {
        case: at,
        status,
        duration: crate::sys::rt::micros(duration),
        peak,
        own: true,
        oom: None,
        slow: None,
        leaked: false,
        key: None,
        entropy: None,
        stdout,
        stderr,
        kept: None,
    }
}

/// What the libFuzzer process `result` gave each input of `paths`, in their order, by the lines of its standard error.
/// libFuzzer ends a line with `Running: <path>` before an input, and with
/// `Executed <path> in <n> ms` after it. The output of a target can come before it on that line. libFuzzer runs the
/// inputs in order, so each input before the last `Running` line passed.
///
/// - The input of that line passed when its `Executed` line came or the process passed. Else it failed, and each input
///   after it did not run (`None`).
/// - A line that names no input of the process is output of the target.
/// - A second line for one input makes the lines unknown. Then, and with no `Running` line, each input takes the status
///   of the process.
fn replay_lines(paths: &[&str], result: &process::ProcessResult) -> Vec<Option<Case>> {
    let index: FastMap<&str, usize> = paths.iter().enumerate().map(|(at, &path)| (path, at)).collect();
    let (mut running, mut executed, mut last) = (vec![false; paths.len()], vec![false; paths.len()], None);
    let lines = result
        .stderr
        .reader()
        .ok()
        .map(|reader| BufReader::new(reader).split(b'\n'));
    let mut known = lines.is_some();
    for line in lines.into_iter().flatten() {
        let Ok(line) = line else {
            known = false;
            break;
        };
        let line = String::from_utf8_lossy(&line);
        let line = line.strip_suffix('\r').unwrap_or(&line);
        let after = |prefix: &str| line.rfind(prefix).and_then(|at| line.get(at + prefix.len()..));
        let started = after("Running: ").and_then(|path| index.get(path));
        let ended = (after("Executed ").and_then(|rest| rest.rsplit_once(" in ")))
            .filter(|(_, time)| time.ends_with(" ms"))
            .and_then(|(path, _)| index.get(path));
        let (at, seen) = match (started, ended) {
            (Some(&at), _) => (at, &mut running),
            (None, Some(&at)) => (at, &mut executed),
            (None, None) => continue,
        };
        if std::mem::replace(&mut seen[at], true) {
            known = false;
            break;
        }
        if started.is_some() {
            last = Some(at);
        }
    }
    let passed = result.status == Status::Exited(0);
    let Some(last) = last.filter(|_| known) else {
        return vec![Some(if passed { Case::Passed } else { Case::Failed }); paths.len()];
    };
    (0..paths.len())
        .map(|at| {
            if at < last || passed || (at == last && executed[at]) {
                Some(Case::Passed)
            } else if at == last {
                Some(Case::Failed)
            } else {
                None
            }
        })
        .collect()
}
