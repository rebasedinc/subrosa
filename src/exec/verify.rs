//! The second run of each reused action of a build with `--verify-reuse`. It runs beside its saved result, in an output
//! directory and an incremental slot of its own, on the saved results of its producers. The two results then compare
//! byte for byte. A second run publishes nothing. A contradiction revokes the saved publication.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use super::{Built, Named, Report, action::Publication, executor, recorded, report, schedule, store_error, weights};
use crate::{
    diagnostic::Diagnostic,
    engine::{Cx, Failure, Query, inputs::Drift},
    format::{
        events::{End, Kind},
        repeat::{self, Names},
        rustc::Reported,
        state::{Persist, Writer},
    },
    model::hash::FastSet,
    plan::{Lowered, Plan, Request},
    project::Root,
    store::{Look, Purity, Recorded, Store},
    sys::{
        fs::At,
        process::{ProcessResult, Status},
    },
    toolchain::Mode,
};

/// The mode that names the incremental slot of a second run, in the length of `build` and of `check`. No compile
/// completes that slot, so each take finds it empty.
pub(super) const AGAIN: &str = "again";

/// An action that runs a second time beside its saved result.
#[derive(Debug)]
pub(super) struct Again {
    pub(super) saved: Arc<Recorded>,
    /// The output directory of the second run and what the comparison gave, once it ended. A run that failed differs.
    /// One that a signal or a limit ended is unverified.
    pub(super) compared: Option<(String, io::Result<(Verdict, u64)>)>,
}

impl Again {
    /// Takes the end of the process of the second run in `dir`, before its retry, its comparison or its failure. An end by
    /// a signal or a limit shows nothing about the saved result.
    pub(super) fn ended(&mut self, result: &ProcessResult, dir: &str) {
        let cut = super::exhausted(result.memory)
            .or_else(|| (!matches!(result.status, Status::Exited(_))).then(|| result.status.ended(None)));
        self.compared = cut.map(|cut| {
            let reason = format!("its second run did not finish: {cut}");
            (dir.to_owned(), Ok((Verdict::Unverified(reason), 0)))
        });
    }

    /// Takes the failure of the second run as its difference `shown`, which keeps the output directory `dir`.
    pub(super) fn failed(&mut self, dir: &mut Option<String>, shown: Vec<String>) {
        if self.compared.is_none() {
            self.compared = dir.take().map(|dir| (dir, Ok((Verdict::Differed(shown), 0))));
        }
    }
}

/// What the second run of a reused action shows.
#[derive(Debug)]
pub enum Verdict {
    /// Both runs gave the same files, inputs, diagnostics, and directives.
    Matched,
    /// Each difference of the two results.
    Differed(Vec<String>),
    /// Why no second run compares with the saved result.
    Unverified(String),
}

/// A reused action, and what its second run shows.
#[derive(Debug)]
pub struct Verified {
    pub(crate) named: Arc<Named>,
    /// Whether the action runs the build script of its unit.
    pub run: bool,
    /// The directory of the saved result.
    pub saved: PathBuf,
    /// The directory of a second run that differs, which stays until a sweep of the store.
    pub again: Option<PathBuf>,
    /// What the second run shows.
    pub verdict: Verdict,
    /// The bytes of the files that compared.
    pub bytes: u64,
}

impl Verified {
    /// The action in words.
    #[must_use]
    pub fn action(&self) -> String {
        match self.run {
            true => format!("the build script of `{}`", self.named.package),
            false => format!("the compile of `{}`", self.named.krate),
        }
    }

    /// SR5084 when the second run gave another result.
    #[must_use]
    pub fn error(&self) -> Option<Diagnostic> {
        let Verdict::Differed(differences) = &self.verdict else {
            return None;
        };
        let message = format!("a second run of {} gave another result", self.action());
        let shown = differences.iter().take(16).cloned();
        let more = differences.len().checked_sub(16).filter(|&more| more > 0);
        let dirs = [("saved", Some(&self.saved)), ("second", self.again.as_ref())]
            .into_iter()
            .filter_map(|(which, dir)| Some(format!("the {which} result is in `{}`", dir?.display())));
        Some(
            shown
                .chain(more.map(|more| format!("{more} more differences")))
                .chain(dirs)
                .fold(Diagnostic::error("SR5084", message), Diagnostic::note),
        )
    }
}

/// The second run of each action of a build that took a saved result, with its verdict in the `verified` of the
/// [`Report`]. It reads `Drift`, so each command runs them again. The value is the number of the actions.
#[derive(Debug)]
pub(crate) struct Repeated;

impl Query for Repeated {
    const NAME: &'static str = "Repeated";
    type Key = (Root, Request, (Mode, PathBuf));
    type Value = usize;

    async fn compute(cx: &mut Cx<'_>, key: &Self::Key) -> Result<usize, Failure> {
        let (root, request, (mode, store)) = key;
        cx.get::<Drift>(&root.dir.to_path_buf()).await?;
        let outcome = cx.get::<Built>(key).await?;
        let units = cx.get::<Plan>(&Plan::key(root, request, *mode)).await?;
        let lowering = cx.get::<Lowered>(&(root.clone(), request.clone(), *mode)).await?;
        let mut exec = executor(cx, (root, request, store), (&units, &lowering)).await?;
        exec.done.clone_from(&outcome.actions);
        if let Some(team) = &mut exec.team {
            team.offline = true;
        }
        // A warm build has no log, and it ran nothing.
        let mut ran = FastSet::default();
        report(cx, |report| {
            let ended = (report.log.events.iter()).filter(|event| matches!(event.kind, Kind::End(End::Ran, _)));
            ran.extend(ended.map(|event| event.action as usize));
        });
        let digests = |index: usize| exec.done[index].as_ref().map(|done| (done.invocation, done.observed));
        // A library for the host and its twin for the target can share one result.
        let mut known: FastSet<_> = ran.iter().filter_map(|&index| digests(index)).collect();
        let reused: Vec<_> = (0..exec.done.len())
            .filter_map(|index| Some((index, digests(index)?)))
            .filter(|&(_, digests)| known.insert(digests))
            .collect();
        let (held, workspace) = (exec.store.clone(), exec.workspace.clone());
        let read = move || {
            let saved = |(index, digests)| (index, recorded(&held, digests, &workspace));
            reused.into_iter().map(saved).collect::<Vec<_>>()
        };
        let mut unverified = BTreeMap::new();
        for (index, saved) in cx.runtime().blocking(0, read).await {
            let run = exec.lowering.unit(index).1;
            match saved {
                None => {
                    unverified.insert(index, "the store holds no record of it");
                }
                Some(saved) if exec.done[index].as_ref().is_none_or(|done| done.dir != saved.dir) => {
                    unverified.insert(index, "the store replaced the saved result");
                }
                // Another machine built it, and the record of the team store names no file that it read.
                Some(saved) if !run && matches!(saved.observed.paths[..], [(_, Look::Tree, _)]) => {
                    unverified.insert(index, "it came from the team store, which `verify-sample` verifies");
                }
                Some(saved) => {
                    let saved = Arc::new(saved);
                    exec.again.insert(index, Again { saved, compared: None });
                }
            }
        }
        let weights = weights(cx.runtime(), &exec, Some(&outcome)).await;
        // The second runs write into a report of their own, so the log and the counts stay those of the build.
        let mut other = Report::default();
        report(cx, |report| {
            if let Some(feed) = &report.feed {
                feed.repeating.store(exec.again.len(), Ordering::Relaxed);
            }
            other.jobs = report.jobs;
            other.operation.clone_from(&report.operation);
            other.budget = report.budget;
            other.room.clone_from(&report.room);
            std::mem::swap(report, &mut other);
        });
        let started = Instant::now();
        let weights = (&weights.0[..], &weights.1[..], &weights.2[..]);
        let mut errors = schedule::run(&mut exec, cx, weights, (false, None)).await;
        report(cx, |report| *report = other);
        errors.extend(exec.end(cx.runtime()).await);
        let mut results = Vec::new();
        for (index, done) in exec.done.iter().enumerate() {
            let Some(done) = done else { continue };
            let (mut again, mut bytes) = (None, 0);
            let verdict = match (exec.again.remove(&index), unverified.get(&index)) {
                (None, None) => continue,
                (None, Some(reason)) => Verdict::Unverified((*reason).to_owned()),
                (Some(Again { compared: None, .. }), _) => Verdict::Unverified("its second run did not end".to_owned()),
                (
                    Some(Again {
                        compared: Some((_, Err(error))),
                        ..
                    }),
                    _,
                ) => {
                    errors.push(store_error(&error));
                    continue;
                }
                (
                    Some(Again {
                        saved,
                        compared: Some((dir, Ok((verdict, read)))),
                    }),
                    _,
                ) => {
                    if matches!(verdict, Verdict::Differed(_)) {
                        again = Some(exec.store.path(&dir));
                        if let Some(key) = saved.publication_key(&done.invocation, &exec.workspace) {
                            let store = exec.store.clone();
                            let revoke = move || store.revoke(&key, &saved);
                            if let Err(error) = cx.runtime().blocking(0, revoke).await {
                                errors.push(store_error(&error));
                            }
                        }
                    }
                    bytes = read;
                    verdict
                }
            };
            results.push(Verified {
                named: exec.named(index),
                run: done.run,
                saved: exec.store.path(&done.dir),
                again,
                verdict,
                bytes,
            });
        }
        let count = results.len();
        report(cx, |report| report.verified = Some((results, started.elapsed())));
        match errors.is_empty() {
            true => Ok(count),
            false => Err((errors.into_iter())
                .map(|error| error.note("this is a second run of `--verify-reuse`"))
                .collect()),
        }
    }
}

impl Publication {
    /// Compares this second run with its saved result, and gives the bytes of the files that it compared.
    pub(super) fn compare(&self, store: &Store, saved: &Recorded) -> io::Result<(Verdict, u64)> {
        let unverified = |reason: String| Ok((Verdict::Unverified(reason), 0));
        if !self.verified {
            return unverified("an input changed during its second run".to_owned());
        }
        if let Purity::Impure(reason) = &self.purity {
            return unverified(format!("its second run has no complete trace: {reason}"));
        }
        let mut differences = Vec::new();
        // The result was reused on the inputs of its record. So another digest shows that a file moved since.
        let looks = |observed: &crate::store::Observed| -> BTreeMap<_, _> {
            (observed.paths.iter())
                .map(|(path, look, digest)| ((path.clone(), *look), *digest))
                .collect()
        };
        let mut read = looks(&self.observed);
        for ((path, look), digest) in looks(&saved.observed) {
            let shown = path.display().to_string();
            match read.remove(&(path, look)) {
                Some(now) if now != digest => return unverified(format!("`{shown}` changed after the build")),
                Some(_) => {}
                None => differences.push(format!("only the saved run read `{shown}`")),
            }
        }
        differences.extend((read.keys()).map(|(path, _)| format!("only the second run read `{}`", path.display())));
        let env = |observed: &crate::store::Observed| observed.env.iter().cloned().collect::<BTreeMap<_, _>>();
        let (first, second) = (env(&saved.observed), env(&self.observed));
        for name in first
            .keys()
            .chain(second.keys())
            .collect::<std::collections::BTreeSet<_>>()
        {
            if first.get(name) != second.get(name) {
                differences.push(format!(
                    "the variable `{}` had another value, or one run did not read it",
                    super::shell::name(name)
                ));
            }
        }
        self.strip(store)?;
        let (names, unpaired) = self.names(store, saved);
        let mut causes = Causes {
            longer: names.iter().map(|(one, _)| [&one[..], b"-"].concat()).collect(),
            names,
            sources: match self.miss.slot {
                Some(_) => (saved.observed.paths.iter())
                    .filter(|(_, look, _)| *look == Look::Content)
                    .filter_map(|(path, ..)| path.to_str())
                    .collect(),
                None => Vec::new(),
            },
            kept: false,
        };
        let (first, mut second) = (files(&store.path(&saved.dir))?, files(&store.path(&self.miss.dir))?);
        for (name, path) in first.iter().filter(|(name, _)| name.ends_with(".dwo")) {
            if let Some(other) = second.get(name) {
                (causes.names).extend(repeat::split(&fs::read(path).at(path)?, &fs::read(other).at(other)?));
            }
        }
        // The metadata of a library comes before its archive, which holds a part of it.
        let mut first: Vec<_> = first.into_iter().collect();
        first.sort_by_key(|(name, _)| !name.ends_with(".rmeta"));
        let (mut bytes, mut unproved) = (0, None);
        for (name, path) in first {
            let Some(other) = second.remove(&name) else {
                differences.push(format!("only the saved result holds `{name}`"));
                continue;
            };
            let (verdict, read) = causes.compare(&name, &path, &other)?;
            bytes += read;
            match verdict {
                Verdict::Matched => {}
                Verdict::Differed(places) => differences.extend(places),
                Verdict::Unverified(reason) => unproved = unproved.or(Some(reason)),
            }
        }
        let mut names = causes.names;
        differences.extend(
            second
                .keys()
                .map(|name| format!("only the second result holds `{name}`")),
        );
        let diagnostics = |given: &[Reported]| {
            let mut lines: Vec<_> = given.iter().map(Reported::json).collect();
            lines.sort_unstable();
            lines.concat().into_bytes()
        };
        let (first, second) = (diagnostics(&saved.diagnostics), diagnostics(&self.diagnostics));
        if repeat::difference(&first, &second, &mut names).is_some() {
            differences.push("the diagnostics differ".to_owned());
        }
        let directives = |found: &Option<crate::toolchain::lower::Found>| {
            let mut text = Writer::into(Vec::new());
            text.option(found.as_ref(), |text, found| found.encode(text));
            text.finish()
        };
        let (first, second) = (directives(&saved.found), directives(&self.found));
        if repeat::difference(&first, &second, &mut names).is_some() {
            differences.push("the directives of the build script differ".to_owned());
        }
        let verdict = match (differences.is_empty(), unproved) {
            (false, _) if !unpaired => Verdict::Differed(differences),
            (false, _) => Verdict::Unverified("the directory names of its two runs do not pair".to_owned()),
            (true, None) => Verdict::Matched,
            (true, Some(reason)) => Verdict::Unverified(reason),
        };
        Ok((verdict, bytes))
    }

    /// The name of each directory of the saved run `saved` with that of the second run, and whether a name has no
    /// partner of its length. A build script or a library that ran again gives equal files in another directory, and the
    /// names of these files tell its partner.
    fn names(&self, store: &Store, saved: &Recorded) -> (Names, bool) {
        let name = |dir: &str| dir.rsplit('/').next().unwrap_or(dir).as_bytes().to_vec();
        let only = |runs: &[String], others: &[String]| -> Vec<_> {
            (runs.iter().filter(|run| !others.contains(run)))
                .map(|run| {
                    let files = files(&store.path(run)).map(|files| files.into_keys().collect::<Vec<_>>());
                    (name(run), files.unwrap_or_default())
                })
                .collect()
        };
        let mut names = vec![(name(&saved.dir), name(&self.miss.dir))];
        let (first, second) = (only(&saved.runs, &self.miss.runs), only(&self.miss.runs, &saved.runs));
        let mut unpaired = first.len() != second.len();
        for (one, files) in first {
            let partners: Vec<_> = second.iter().filter(|(_, others)| *others == files).collect();
            match partners[..] {
                [(two, _)] => names.push((one, two.clone())),
                _ => unpaired = true,
            }
        }
        let slot = (self.miss.slot.as_ref()).and_then(|slot| slot.dir.file_name().and_then(OsStr::to_str));
        if let Some(slot) = slot {
            // A busy slot gives the run the next one, with a longer name.
            let unit = slot.strip_suffix(AGAIN);
            unpaired |= unit.is_none();
            names.extend(
                unit.into_iter().flat_map(|unit| {
                    ["build", "check"].map(|mode| (format!("{unit}{mode}").into_bytes(), slot.into()))
                }),
            );
        }
        unpaired |= names.iter().any(|(one, two)| one.len() != two.len());
        (names, unpaired)
    }
}

/// Each entry below `dir` that is no directory, by its name there with the letters of a compiler session as zeros.
fn files(dir: &Path) -> io::Result<BTreeMap<String, PathBuf>> {
    let (mut found, mut dirs) = (BTreeMap::new(), vec![(String::new(), dir.to_path_buf())]);
    while let Some((above, dir)) = dirs.pop() {
        for (name, entry) in crate::sys::fs::entries(&dir).at(&dir)? {
            let name = format!("{above}{}", repeat::stable(&name.to_string_lossy()));
            match entry.file_type()?.is_dir() {
                true => dirs.push((format!("{name}/"), entry.path())),
                false => drop(found.insert(name, entry.path())),
            }
        }
    }
    Ok(found)
}

/// What explains a difference between the files of two runs.
struct Causes<'a> {
    names: Names,
    /// Each name with one more letter. A compile beside another one of its unit takes a slot with such a name.
    longer: Vec<Vec<u8>>,
    /// The files that an incremental compile read.
    sources: Vec<&'a str>,
    /// Whether the saved metadata describes an earlier text of one of them ([`repeat::kept`]).
    kept: bool,
}

impl Causes<'_> {
    /// Compares the file `second` of a second run with the saved file `first` of the same `name`, and gives its bytes.
    fn compare(&mut self, name: &str, first: &Path, second: &Path) -> io::Result<(Verdict, u64)> {
        let differed = |at: &str| Verdict::Differed(vec![format!("`{name}` differs at {at}")]);
        let (one, two) = (
            fs::symlink_metadata(first).at(first)?,
            fs::symlink_metadata(second).at(second)?,
        );
        if one.file_type() != two.file_type() {
            return Ok((differed("its kind"), 0));
        }
        let [first, second] = match one.is_symlink() {
            true => [first, second].map(|link| fs::read_link(link).map(|to| to.into_os_string().into_encoded_bytes())),
            false => {
                let open = |path: &Path| fs::File::open(path).at(path);
                if one.len() == two.len() && crate::sys::fs::equal_bytes(&open(first)?, &open(second)?, one.len())? {
                    return Ok((Verdict::Matched, two.len()));
                }
                [first, second].map(|path| fs::read(path).at(path))
            }
        };
        let (first, second) = (first?, second?);
        let bytes = second.len() as u64;
        if name.ends_with(".rmeta")
            && let Some((source, digests)) = repeat::kept(&first, &second, &self.sources)
        {
            self.kept = true;
            self.names.extend(digests);
            let reason = format!("rustc kept its metadata from an earlier text of `{source}`");
            return Ok((Verdict::Unverified(reason), bytes));
        }
        let at = match self.kept && name.ends_with(".rlib") {
            true => repeat::objects(&first, &second, &mut self.names),
            false => repeat::difference(&first, &second, &mut self.names),
        };
        let verdict = match at {
            None => Verdict::Matched,
            Some(_)
                if repeat::opaque(&first, &self.names)
                    || self.longer.iter().any(|name| repeat::holds(&first, name)) =>
            {
                Verdict::Unverified(format!("the names of its directories can change any byte of `{name}`"))
            }
            Some(at) => differed(&format!("byte {at}")),
        };
        Ok((verdict, bytes))
    }
}
