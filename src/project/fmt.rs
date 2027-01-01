//! The native check of `sr fmt`: each crate root and each module file that it declares, formatted by rsc with the
//! settings of the nearest rustfmt configuration up to the root. It runs in each project whose `[format] engine` is not
//! `rustfmt`. In a Cargo checkout it reads the Cargo files, and it lowers no trial.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    diagnostic::{Diagnostic, Severity},
    digest::{B3, Domain, Encoder},
    engine::{
        Cx, Failure, Query, Reads, Value,
        inputs::{Digest, FileDigest, RealPath},
    },
    exec::{Format, Report, team},
    format::{gitignore, state::persist},
    model::{Names, Sym, hash::FastMap},
    project::{
        self, Crate, Edition, FormatSettings, Manifest, Root, RustSources,
        modules::{Children, declared, module_dir},
        role,
    },
    store::{Observed, team::Team},
    sys::{
        fs::{normal, slashed},
        rt,
    },
};

/// The files of one project that one check reads at most.
const FILES: usize = 100_000;
/// A check reads its next file while the files that wait for a layout or get one have fewer bytes. A layout takes up to
/// 11 times the bytes of its file, so this also bounds the large files that the threads format at once.
const AHEAD: usize = 4 << 20;
/// The most threads of a check. They take no slot of the machine: a check of a large project takes less than a second,
/// and a person who formats during a build would wait for one.
const THREADS: usize = 6;

/// The native check of each crate root of a project.
pub(crate) struct Natively;

/// What the native check gave.
#[derive(Debug, Default)]
pub(crate) struct Native {
    /// Each crate root, with the digest of its diff when one of its files drifts.
    pub(crate) roots: Vec<Format>,
    /// The real path of each file that drifts, relative to the root, the digest of the bytes that the check read, and
    /// the formatted text.
    pub(crate) files: Vec<(String, B3, String)>,
    /// The diff of each crate root that drifts, in the order of the roots, as `rustfmt --check` prints it.
    pub(crate) diffs: Vec<String>,
    /// SR8203 for each rustfmt configuration with keys without an effect. A warm check reads no configuration. And SR9004
    /// for each item that keeps its text.
    pub(crate) warnings: Vec<Diagnostic>,
}

persist!(Native {
    roots,
    files,
    diffs,
    warnings
});

/// The check of one file, which [`Natively`] keeps while the file and the sources of its package stay the same.
pub(crate) struct Checked;

/// The formatted text of a file that drifts, and the hunks of its diff.
type Drift = Option<(String, Vec<(usize, String)>)>;

/// The drift of a file, the child files that its declarations select, and its reports.
type Layout = (Drift, Children, Vec<Diagnostic>);

/// What the check of one file gave.
#[derive(Clone, Debug)]
pub(crate) struct File {
    /// The digest of the bytes that the check read.
    digest: B3,
    drift: Drift,
    /// Each child file that its `mod` declarations select.
    children: Children,
    /// The error of a file that keeps its text, or a warning for each item that does.
    reports: Vec<Diagnostic>,
}

persist!(File {
    digest,
    drift,
    children,
    reports
});

impl Query for Checked {
    const NAME: &'static str = "NativeFormattedFile";
    /// The package directory and the file from there, the directory of the children of the file, and the digest of its
    /// edition and its options.
    type Key = ((PathBuf, PathBuf), PathBuf, B3);
    type Value = File;

    // Only `Natively` formats, several files at a time. It replaces this record after one of its reads changes.
    async fn compute(_: &mut Cx<'_>, _: &Self::Key) -> Result<File, Failure> {
        Err(Vec::new())
    }
}

/// A file that the native check formats, with the settings of the crate root that declares it.
#[derive(Clone)]
struct Pending {
    /// The package directory, relative to the root.
    dir: PathBuf,
    /// The package directory.
    package: PathBuf,
    /// The file, relative to the package directory. A path attribute can name one above it.
    file: PathBuf,
    /// The directory of the children of the file.
    base: PathBuf,
    edition: Edition,
    options: rsc_fmt::Options,
    /// The digest of `edition` and `options`.
    settings: B3,
}

impl Pending {
    fn key(&self) -> <Checked as Query>::Key {
        (
            (self.package.clone(), self.file.clone()),
            self.base.clone(),
            self.settings,
        )
    }

    fn path(&self) -> PathBuf {
        normal(&self.package.join(&self.file))
    }

    /// The file relative to the root, with `/`, as the diff names it.
    fn shown(&self) -> String {
        slashed(&normal(&self.dir.join(&self.file)))
    }

    fn child(&self, (_, file, base): &(usize, PathBuf, PathBuf)) -> Self {
        Self {
            file: file.clone(),
            base: base.clone(),
            ..self.clone()
        }
    }
}

/// One signed check covers the project. The native formatter reads its own code, root settings and the
/// source inventory of each package. A missing or explicitly named module outside that inventory stays local.
async fn shared(
    cx: &mut Cx<'_>,
    roots: &[(Format, Pending, Ignored)],
) -> Result<Option<(Team, B3, BTreeSet<PathBuf>)>, Failure> {
    let Some((team, false)) = team::connection(cx).await? else {
        return Ok(None);
    };
    let Some(program) = crate::sys::process::program() else {
        return Ok(None);
    };
    let Some(binary) = *cx.get::<Digest>(&program.to_owned()).await? else {
        return Ok(None);
    };
    let mut key = Encoder::new(Domain::Invocation);
    key.str("native format");
    key.digest(&binary);
    key.count(roots.len());
    let mut packages = BTreeSet::new();
    let mut files = BTreeSet::new();
    for (_, pending, ignored) in roots {
        if !ignored.patterns.is_empty() {
            return Ok(None);
        }
        key.str(&slashed(&pending.dir));
        key.str(&slashed(&pending.file));
        key.digest(&pending.settings);
        if packages.insert(&pending.package) {
            let sources = cx.get::<RustSources>(&pending.package).await?;
            key.count(sources.len());
            for (name, path) in &*sources {
                if files.len() == FILES {
                    return Ok(None);
                }
                let Some(digest) = *cx.get::<Digest>(path).await? else {
                    return Ok(None);
                };
                key.str(name);
                key.digest(&digest);
                files.insert(path.clone());
            }
        }
    }
    Ok(Some((team, key.finish(), files)))
}

impl Query for Natively {
    const NAME: &'static str = "NativeFormatted";
    type Key = Root;
    type Value = Native;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<Native, Failure> {
        let mut native = Native::default();
        let mut roots = Vec::new();
        for (dir, file, edition, format) in crate_roots(cx, root).await? {
            let (_, options, ignored, warning) = settings(cx, root, &format.path, edition).await?;
            native
                .warnings
                .extend(warning.filter(|warning| !native.warnings.contains(warning)));
            let pending = Pending {
                package: root.dir.join(&dir),
                dir,
                base: module_dir(&file, true),
                file,
                edition,
                options,
                settings: B3::of(format!("{} {options:?}", edition.as_str()).as_bytes()),
            };
            roots.push((format, pending, ignored));
        }
        let shared = shared(cx, &roots).await?;
        if let Some((team, key, _)) = &shared
            && let Some((effects, _, measured)) = team.pass(cx.runtime(), key).await.map_err(team::failed)?
        {
            if effects.cases.is_some() || effects.inputs != Observed::default() {
                return Err(team::failed(crate::format::team::invalid()));
            }
            if let Some(report) = cx.lent::<Report>() {
                report.remote += measured;
            }
            native.roots = roots.into_iter().map(|(format, ..)| format).collect();
            return Ok(native);
        }
        let mut checked = check_all(cx, roots.iter().map(|(_, pending, _)| pending.clone()).collect()).await?;
        if let Some((team, key, files)) = shared
            && team.stage.is_some()
            && checked.iter().all(|(((package, path), ..), file)| {
                file.drift.is_none()
                    && file.reports.is_empty()
                    && files.contains(&package.join(path))
                    && file
                        .children
                        .iter()
                        .all(|(_, child, _)| files.contains(&package.join(child)))
            })
        {
            cx.runtime()
                .blocking(0, move || team.stage_pass(key, &Observed::default(), 0, None))
                .await
                .map_err(team::failed)?;
        }
        let real = cx.get::<RealPath>(&root.dir.to_path_buf()).await?;
        // A file that two crate roots declare drifts once, for the first root, as `cargo fmt` prints it.
        let (mut seen, mut edited) = (BTreeSet::new(), BTreeSet::new());
        for (mut format, pending, ignored) in roots {
            let mut diff = String::new();
            let mut stack = vec![pending];
            while let Some(pending) = stack.pop() {
                let shown = pending.shown();
                if !seen.insert(shown.clone()) {
                    continue;
                }
                // A path attribute can name a file that does not exist, for example one that a build writes.
                let Some(mut file) = checked.remove(&pending.key()) else {
                    continue;
                };
                if ignored.takes(&pending.path()) {
                    (file.drift, file.reports) = (None, Vec::new());
                }
                if let Some((text, hunks)) = file.drift {
                    // A link gives a file a second path. The file gets one edit, at its real path, and the link stays.
                    // A file outside the root belongs to no edit set of the project.
                    let path = cx.get::<RealPath>(&pending.path()).await?;
                    let below = |path: &Path| path.strip_prefix((*real).as_deref()?).map(slashed).ok();
                    if let Some(path) = (*path).as_deref().and_then(below) {
                        diff.push_str(&titled(&shown, &hunks));
                        if edited.insert(path.clone()) {
                            native.files.push((path, file.digest, text));
                        }
                    }
                }
                let is_error = |report: &Diagnostic| report.severity == Severity::Error;
                let (errors, warnings): (Vec<_>, Vec<_>) = file.reports.into_iter().partition(is_error);
                format.errors.extend(errors);
                native.warnings.extend(warnings);
                // Declaration order, as rustfmt visits the children.
                stack.extend(file.children.iter().rev().map(|child| pending.child(child)));
            }
            if !diff.is_empty() {
                format.drift = Some(B3::of(diff.as_bytes()));
                native.diffs.push(diff);
            }
            native.roots.push(format);
        }
        Ok(native)
    }
}

/// The check of each file that the crate roots `waiting` reach through their declarations. A file keeps its record
/// while none of its reads change. The others are read here, less than [`AHEAD`] before their layout, so the check
/// holds the texts of a few files and not of the project. A module file that does not exist has no check. A crate root
/// that does not exist has an error.
async fn check_all(
    cx: &mut Cx<'_>,
    mut waiting: VecDeque<Pending>,
) -> Result<BTreeMap<<Checked as Query>::Key, File>, Failure> {
    let jobs = (cx.lent::<Report>().map(|report| report.jobs)).unwrap_or_else(|| cx.runtime().tokens().count());
    let most = jobs.clamp(1, THREADS);
    let queue = Arc::new(rt::Mutex::new(Queue::default()));
    let (done, mut results) = rt::channel();
    let done = Arc::new(done);
    let roots = waiting.len();
    let (mut checked, mut known) = (BTreeMap::new(), BTreeSet::new());
    // The bytes of the files that have no result yet, and one for each of these files.
    let mut ahead = 0;
    while ahead > 0 || !waiting.is_empty() {
        let (pending, file) = if ahead < AHEAD
            && let Some(pending) = waiting.pop_front()
        {
            let key = pending.key();
            if !known.insert(key.clone()) {
                continue;
            }
            if known.len() > FILES {
                return Err(vec![Diagnostic::error(
                    "SR8201",
                    format!("more than {FILES} files to format"),
                )]);
            }
            if let Some(saved) = cx.recall::<Checked>(&key, |_| true).await? {
                (pending, (*saved).clone())
            } else if let Some((digest, source)) = cx.take_hashed(&pending.path()).await? {
                let sources = cx.get::<RustSources>(&pending.package).await?;
                ahead += source.len() + 1;
                let start = {
                    let mut queue = queue.lock();
                    queue.files.push_back((pending, digest, source, sources));
                    let start = queue.threads < most;
                    queue.threads += usize::from(start);
                    start
                };
                if start {
                    let (queue, done) = (Arc::clone(&queue), Arc::clone(&done));
                    cx.runtime().tokens().detach(move || format_files(&queue, &done));
                }
                continue;
            } else if known.len() <= roots {
                let message = format!("cannot read `{}`", pending.shown());
                let missing = File {
                    digest: B3::of(b""),
                    drift: None,
                    children: Vec::new(),
                    reports: vec![Diagnostic::error("SR8201", message)],
                };
                (pending, missing)
            } else {
                continue;
            }
        } else {
            let (pending, digest, size, result) = results.next().await.expect("this future holds a sender");
            ahead -= size;
            let (drift, children, reports) = result.unwrap_or_else(|panic| resume_unwind(panic))?;
            // The record reads the file and the sources of its package, as the check read them.
            let since = cx.mark();
            cx.get::<FileDigest>(&pending.path()).await?;
            cx.get::<RustSources>(&pending.package).await?;
            let file = File {
                digest,
                drift,
                children,
                reports,
            };
            cx.remember::<Checked>(&pending.key(), file.clone(), since).await?;
            (pending, file)
        };
        // A file outside the root belongs to no edit set of the project.
        let children = file.children.iter().map(|child| pending.child(child));
        waiting.extend(children.filter(|child| !child.shown().starts_with("../")));
        checked.insert(pending.key(), file);
    }
    Ok(checked)
}

/// A file that the check read: what to format, the digest and the bytes of the file, and the sources of its package.
type Read = (Pending, B3, Arc<rt::Bytes>, Value<Vec<(String, PathBuf)>>);

/// The result of one file: the file, its digest, its bytes and one more, and its layout or the panic of its thread.
type Done = (Pending, B3, usize, std::thread::Result<Result<Layout, Failure>>);

/// The files that wait for a thread, and the threads that take them.
#[derive(Default)]
struct Queue {
    files: VecDeque<Read>,
    threads: usize,
}

/// Formats the next file of `queue` until none waits, and sends each result. So a thread never waits for the root.
fn format_files(queue: &rt::Mutex<Queue>, done: &rt::Sender<Done>) {
    loop {
        let next = {
            let mut queue = queue.lock();
            let next = queue.files.pop_front();
            queue.threads -= usize::from(next.is_none());
            next
        };
        let Some((pending, digest, source, sources)) = next else {
            return;
        };
        let result = catch_unwind(AssertUnwindSafe(|| format_file(&pending, &source, &sources)));
        // The root ended early, after an error or an interrupt.
        if !done.send((pending, digest, source.len() + 1, result)) {
            return;
        }
    }
}

/// Parses and formats one file. Gives its drift, the child files that its declarations select, and its reports. A file
/// with an error has no drift, and its other declarations still select their files.
fn format_file(pending: &Pending, source: &[u8], sources: &[(String, PathBuf)]) -> Result<Layout, Failure> {
    let tree = rsc_syntax::parse(source, project::syntax(pending.edition));
    let children = declared(&tree, &pending.file, pending.base.clone(), sources)?;
    let shown = pending.shown();
    let (drift, reports) = match project::format_tree(tree, pending.options) {
        Ok((output, kept)) => {
            let kept = kept.into_iter().map(|report| refused(report, &shown, source));
            let drift = (*output != *source).then(|| {
                let text = String::from_utf8(output.into_owned()).expect("the formatter parsed its layout");
                let hunks = hunks(&String::from_utf8_lossy(source), &text);
                (text, hunks)
            });
            (drift, kept.collect())
        }
        Err(error) => (None, vec![refused(error, &shown, source)]),
    };
    Ok((drift, children, reports))
}

/// The crate root that holds a file of a project at the root, or a file in a directory. The nearest manifest above it
/// gives the crate roots, because discovery took that package for a member. So the cost of one text does not grow with
/// the project, and an error of another package does not stop it. SR4003 when no crate root there holds the file.
#[derive(Debug)]
struct Holder;

impl Query for Holder {
    const NAME: &'static str = "FormatHolder";
    type Key = (Root, PathBuf);
    type Value = Format;

    async fn compute(cx: &mut Cx<'_>, (root, path): &Self::Key) -> Result<Format, Failure> {
        let mut roots = Vec::new();
        for dir in path.ancestors() {
            let Ok(member) = dir.strip_prefix(&root.dir) else { break };
            if cx.get::<FileDigest>(&dir.join(root.manifest())).await?.is_some() {
                if let Some((name, crates)) = project::crates(cx, root, member).await? {
                    append_roots(cx.names(), (member, name, &crates), &mut roots);
                }
                break;
            }
        }
        crate::exec::holder(roots.into_iter().map(|(.., format)| format), (&root.dir, path))
    }
}

/// The settings of the crate root that holds the file `path` of the project at `root` ([`Holder`]).
pub(crate) async fn held(cx: &mut impl Reads, root: &Root, path: &Path) -> Result<FormatSettings, Failure> {
    let format = cx.get::<Holder>(&(root.clone(), path.to_owned())).await?;
    let edition = Edition::parse(&format.edition).expect("the edition of a crate");
    settings(cx, root, &format.path, edition).await
}

/// The crate root of `package` that holds the file `path`, as [`Holder`] selects it, for an editor that has the package.
#[cfg(feature = "editor")]
pub(crate) fn for_member(
    cx: &impl Reads,
    root: &Root,
    path: &Path,
    package: &project::Package,
) -> Result<(Edition, Format), Failure> {
    let mut roots = Vec::new();
    append_roots(cx.names(), (&package.dir, package.name, &package.crates), &mut roots);
    let format = crate::exec::holder(roots.into_iter().map(|(.., format)| format), (&root.dir, path))?;
    Ok((Edition::parse(&format.edition).expect("the edition of a crate"), format))
}

/// The files that keep their text: those that the patterns of the key `ignore` take, as a `.gitignore` in the directory of
/// the configuration.
#[derive(Debug, Default)]
pub(crate) struct Ignored {
    pub(crate) dir: PathBuf,
    pub(crate) patterns: Vec<gitignore::Pattern>,
}

impl Ignored {
    /// Whether the file `path` keeps its text.
    pub(crate) fn takes(&self, path: &Path) -> bool {
        path.strip_prefix(&self.dir)
            .is_ok_and(|path| gitignore::takes(&self.patterns, &slashed(path), false) == Some(true))
    }
}

type CrateRoot = (PathBuf, PathBuf, Edition, Format);

/// The settings of the crate root `shown`, relative to the root, with `/`: the nearest rustfmt configuration from its
/// directory up to the root, as the editor reads it. The root `[toolchain] channel` decides whether nightly keys count.
/// In a trial, the toolchain file of the root decides. SR8202 for a key that the native formatter does not read.
pub(crate) async fn settings(
    cx: &mut impl Reads,
    root: &Root,
    shown: &str,
    edition: Edition,
) -> Result<FormatSettings, Failure> {
    let dir = root
        .dir
        .join(Path::new(shown).parent().unwrap_or_else(|| Path::new("")));
    let dirs = dir.ancestors().take_while(|parent| parent.starts_with(&root.dir));
    let nightly = if root.trial.is_some() {
        project::import::selects_nightly(cx, &root.dir).await?
    } else {
        let manifest = (root.native(), PathBuf::new(), role(root, Path::new("")));
        let draft = cx.get::<Manifest>(&manifest).await?;
        let toolchain = (*draft).as_ref().and_then(|draft| draft.settings.toolchain.as_ref());
        project::nightly(toolchain).is_none()
    };
    project::format_settings(cx, dirs, (Some(project::syntax(edition)), nightly)).await
}

/// The root file of each crate of each member of the project at `root`, once for each file: its package directory
/// relative to the root, its path from there, its edition, and its check with no drift.
pub(crate) async fn crate_roots(cx: &mut impl Reads, root: &Root) -> Result<Vec<CrateRoot>, Failure> {
    let mut roots = Vec::new();
    for dir in project::member_dirs(cx, root).await? {
        let package = project::member(cx, root, &dir).await?;
        append_roots(cx.names(), (&package.dir, package.name, &package.crates), &mut roots);
    }
    Ok(roots)
}

fn append_roots(names: &Names, (dir, package, crates): (&Path, Sym, &[Crate]), roots: &mut Vec<CrateRoot>) {
    let names = names.read();
    for krate in crates {
        let file = PathBuf::from(names.text(krate.path));
        let path = slashed(&dir.join(&file));
        if roots.iter().any(|(.., known)| known.path == path) {
            continue;
        }
        let format = Format {
            package: names.text(package).to_owned(),
            krate: names.text(krate.name).to_owned(),
            kind: krate.kind,
            path,
            edition: krate.edition.as_str().to_owned(),
            config: None,
            drift: None,
            errors: Vec::new(),
        };
        roots.push((dir.to_path_buf(), file, krate.edition, format));
    }
}

/// The bytes of `source`, formatted with its settings on the compute worker, with no store and no process, and the
/// warnings of the settings and of the formatter. A report of the formatter shows its place in `source`.
pub(crate) async fn format_buffer(
    runtime: &rt::Context,
    (path, source): (&Path, Vec<u8>),
    (edition, mut options, ignored, warning): FormatSettings,
) -> Result<(rt::Bytes, Vec<Diagnostic>), Failure> {
    options.disable_all_formatting |= ignored.takes(path);
    let budget = runtime.buffers().clone();
    let name = slashed(path);
    let format = move || {
        let tree = rsc_syntax::parse(&source, edition);
        project::format_tree(tree, options)
            .and_then(|(output, kept)| {
                let copy = budget.read(output.as_ref(), output.len() as u64);
                let copy = copy.map_err(|error| Diagnostic::error("SR8201", error.to_string()))?;
                let kept = kept.into_iter().map(|report| refused(report, &name, &source));
                Ok((copy, warning.into_iter().chain(kept).collect()))
            })
            .map_err(|error| vec![refused(error, &name, &source)])
    };
    runtime.compute(format).await
}

/// The report of the formatter for the text `source` of the file `name`. A warning is about one item of the file.
fn refused(mut report: Diagnostic, name: &str, source: &[u8]) -> Diagnostic {
    let part = match report.severity {
        Severity::Error => "",
        Severity::Warning => "an item of ",
    };
    report.message = format!("cannot format {part}`{name}` — {}", report.message);
    report.with_source(name, String::from_utf8_lossy(source))
}

/// One line of a diff: unchanged, only in the original, or only in the formatted text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Line<'a> {
    Both(&'a str),
    Original(&'a str),
    Formatted(&'a str),
}

/// The cells of the table of the longest common subsequence. A larger change is split where [`SYNC`] lines agree.
const TABLE: usize = 1 << 22;

/// Equal lines in a row that end a change of more than [`TABLE`] cells. Within [`WINDOW`] lines of its start.
const SYNC: usize = 3;
const WINDOW: usize = 2048;

/// The lines of `original` and `formatted` in order, as `diff::lines` 0.1.13 of rustfmt gives them: `str::lines`, their
/// common prefix and suffix, the longest common subsequence of the rest walked back from its end (a formatted line first,
/// then an original line, then a common one), and one empty line for a final line end.
fn lines<'a>(original: &'a str, formatted: &'a str) -> Vec<Line<'a>> {
    let (a, b): (Vec<&str>, Vec<&str>) = (original.lines().collect(), formatted.lines().collect());
    let mut out = Vec::with_capacity(a.len().max(b.len()));
    align(&a, &b, &mut out);
    match (original.ends_with('\n'), formatted.ends_with('\n')) {
        (true, true) => out.push(Line::Both("")),
        (true, false) => out.push(Line::Original("")),
        (false, true) => out.push(Line::Formatted("")),
        (false, false) => {}
    }
    out
}

/// The lines of `a` and `b` in diff order. A change larger than [`TABLE`] cells, which rustfmt tables in full, ends at the
/// nearest [`SYNC`] equal lines, so a file with distant changes gives one hunk per change. Without them it gives all of
/// its original lines, then all of its formatted lines.
fn align<'a>(mut a: &[&'a str], mut b: &[&'a str], out: &mut Vec<Line<'a>>) {
    loop {
        let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
        let suffix = (a[prefix..].iter().rev())
            .zip(b[prefix..].iter().rev())
            .take_while(|(x, y)| x == y)
            .count();
        out.extend(a[..prefix].iter().map(|&line| Line::Both(line)));
        let (x, y) = (&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]);
        if (x.len() + 1).saturating_mul(y.len() + 1) <= TABLE {
            table(x, y, out);
        } else if let Some((i, j)) = sync(x, y) {
            table(&x[..i], &y[..j], out);
            (a, b) = (&a[prefix + i..], &b[prefix + j..]);
            continue;
        } else {
            out.extend(x.iter().map(|&line| Line::Original(line)));
            out.extend(y.iter().map(|&line| Line::Formatted(line)));
        }
        out.extend(a[a.len() - suffix..].iter().map(|&line| Line::Both(line)));
        return;
    }
}

/// The first [`SYNC`] equal lines `x[i..]` and `y[j..]` with the least `i + j` inside [`WINDOW`]. `x` and `y` start with
/// a change, so the lines are never at `(0, 0)`.
fn sync(x: &[&str], y: &[&str]) -> Option<(usize, usize)> {
    let starts = |lines: &[&str]| lines.len().saturating_sub(SYNC - 1).min(WINDOW);
    let mut at: FastMap<&[&str], usize> = FastMap::default();
    for j in (0..starts(y)).rev() {
        at.insert(&y[j..j + SYNC], j);
    }
    (0..starts(x))
        .filter_map(|i| at.get(&x[i..i + SYNC]).map(|&j| (i, j)))
        .min_by_key(|&(i, j)| i + j)
}

/// The longest common subsequence of `x` and `y`, walked back from its end: a formatted line first, then an original
/// line, then a common one.
fn table<'a>(x: &[&'a str], y: &[&'a str], out: &mut Vec<Line<'a>>) {
    // `table[i * width + j]` is the length of the common subsequence of `x[..i]` and `y[..j]`.
    let width = y.len() + 1;
    let mut table = vec![0u32; (x.len() + 1) * width];
    for (i, l) in x.iter().enumerate() {
        for (j, r) in y.iter().enumerate() {
            table[(i + 1) * width + j + 1] = if l == r {
                table[i * width + j] + 1
            } else {
                table[i * width + j + 1].max(table[(i + 1) * width + j])
            };
        }
    }
    let (start, (mut i, mut j)) = (out.len(), (x.len(), y.len()));
    loop {
        let here = table[i * width + j];
        if j > 0 && (i == 0 || here == table[i * width + j - 1]) {
            j -= 1;
            out.push(Line::Formatted(y[j]));
        } else if i > 0 && (j == 0 || here == table[(i - 1) * width + j]) {
            i -= 1;
            out.push(Line::Original(x[i]));
        } else if i > 0 && j > 0 {
            (i, j) = (i - 1, j - 1);
            out.push(Line::Both(x[i]));
        } else {
            break;
        }
    }
    out[start..].reverse();
}

/// The hunks of the diff of `rustfmt --check`: each change with three lines of context, and the number of its first line
/// in the original. `make_diff` of rustfmt gives them. None when only the line ends differ.
fn hunks(original: &str, formatted: &str) -> Vec<(usize, String)> {
    const CONTEXT: usize = 3;
    let mut hunks: Vec<(usize, String)> = Vec::new();
    let mut queue: std::collections::VecDeque<&str> = std::collections::VecDeque::with_capacity(CONTEXT);
    let mut since = CONTEXT + 1;
    let mut line_orig = 1;
    for line in lines(original, formatted) {
        let (prefix, text) = match line {
            Line::Both(text) => {
                if queue.len() >= CONTEXT {
                    queue.pop_front();
                }
                if since < CONTEXT {
                    if let Some((_, body)) = hunks.last_mut() {
                        body.extend([" ", text, "\n"]);
                    }
                } else {
                    queue.push_back(text);
                }
                line_orig += 1;
                since += 1;
                continue;
            }
            Line::Original(text) => ("-", text),
            Line::Formatted(text) => ("+", text),
        };
        if since >= CONTEXT {
            hunks.push((line_orig - queue.len(), String::new()));
        }
        let (_, body) = hunks.last_mut().expect("a hunk");
        while let Some(context) = queue.pop_front() {
            body.extend([" ", context, "\n"]);
        }
        body.extend([prefix, text, "\n"]);
        line_orig += usize::from(prefix == "-");
        since = 0;
    }
    hunks
}

/// The diff of `rustfmt --check` for the file `shown` from its `hunks`: each under the title `Diff in {shown}:{line}:`, as
/// `print_diff` of rustfmt prints it.
fn titled(shown: &str, hunks: &[(usize, String)]) -> String {
    if hunks.is_empty() {
        return format!("Incorrect newline style in {shown}\n");
    }
    (hunks.iter())
        .map(|(line, body)| format!("Diff in {shown}:{line}:\n{body}"))
        .collect()
}

#[cfg(test)]
mod tests {
    /// Contract: each distant change of a large file is its own hunk with three lines of context, as the full table of
    /// rustfmt gives it. Catches a diff that prints each line between the first and the last change: 2,981 lines on
    /// each side pass the table of 4,194,304 cells. Oracle: the two hunks of `diff -U3` of the same texts.
    #[test]
    fn distant_changes_of_a_large_file_give_one_hunk_each() {
        let text = |changed: &[usize]| -> String {
            (0..3000)
                .map(|i| {
                    if changed.contains(&i) {
                        format!("LINE {i}\n")
                    } else {
                        format!("line {i}\n")
                    }
                })
                .collect()
        };
        let hunk = |i: usize| {
            format!(
                " line {}\n line {}\n line {}\n-line {i}\n+LINE {i}\n line {}\n line {}\n line {}\n",
                i - 3,
                i - 2,
                i - 1,
                i + 1,
                i + 2,
                i + 3
            )
        };
        assert_eq!(
            super::hunks(&text(&[]), &text(&[10, 2990])),
            [(8, hunk(10)), (2988, hunk(2990))]
        );
    }
}
