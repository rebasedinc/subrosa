//! The run units of a test bundle: the record of what each one runs, from the plan and the
//! build of the host that writes the bundle, with each path from the root or the target directory, and their run on a
//! host that runs no compile.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::{Built, Report, action::Exec, executor, foreign, report, runner, store_error};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, B3Stream},
    engine::{Cx, Failure, Query, inputs::Drift},
    format::{
        bundle::{self, Base, File, Value},
        events::End,
    },
    model::{Interner, hash::FastMap},
    plan::{Lowered, Plan, Request},
    project::{CrateKind, Root},
    sys::fs::slashed,
    toolchain::{
        Mode,
        lower::{Arg, Found, Sink, Symbol},
    },
};

/// What `sr test --bundle` takes from the build of its tests in place of their runs: the
/// record of each run unit, each file that the records name, and the diagnostics of each run unit that it leaves out.
#[derive(Debug, Default)]
pub struct Bundle {
    /// The target of the run units.
    pub target: String,
    /// The profile of the run units.
    pub profile: String,
    /// The record of each run unit, in plan order.
    pub units: Vec<bundle::RunUnit>,
    /// Each file that a record names, by its digest, once, in the order of the digests.
    pub files: Files,
    /// SR5055 for the run units that need a compile when they run, and SR0018 for each run unit that needs what no
    /// other host holds.
    pub diagnostics: Vec<Diagnostic>,
}

/// Each file of a bundle, by its digest, and where its bytes are.
pub type Files = Vec<(B3, Held)>;

/// Where the bytes of a file of a bundle are.
#[derive(Debug)]
pub enum Held {
    /// In this file.
    Path(PathBuf),
    /// Here.
    Bytes(Vec<u8>),
}

/// The record of each run unit of the build of the tests of `sr test --bundle`, which goes into the `Tests` of the
/// `Report`. It reads `Drift`, so each operation describes them again, and `Built`, so a
/// warm build keys no action. The value is the number of run units.
#[derive(Debug)]
pub(crate) struct Bundled;

impl Query for Bundled {
    const NAME: &'static str = "Bundled";
    type Key = (Root, Request, (Mode, PathBuf));
    type Value = usize;

    async fn compute(cx: &mut Cx<'_>, key: &Self::Key) -> Result<usize, Failure> {
        let (root, request, (mode, store)) = key;
        cx.get::<Drift>(&root.dir.to_path_buf()).await?;
        let outcome = cx.get::<Built>(key).await?;
        let units = cx.get::<Plan>(&Plan::key(root, request, *mode)).await?;
        let whole = cx.get::<Plan>(&Plan::key(root, &request.whole(), *mode)).await?;
        let lowering = cx.get::<Lowered>(&(root.clone(), request.clone(), *mode)).await?;
        let mut exec = executor(cx, (root, request, store), (&units, &lowering)).await?;
        exec.done.clone_from(&outcome.actions);
        let covered = super::covered(&units, &lowering, &Report::default(), Some(&outcome));
        let mut diagnostics: Vec<Diagnostic> = compiled(&whole, &exec.names.read()).into_iter().collect();
        let mut unhashed = Vec::new();
        for test in 0..exec.tests.len() {
            match exec.unhashed(test, &covered) {
                Ok(unit) => unhashed.push(unit),
                Err(refused) => diagnostics.extend(refused),
            }
        }
        let held = exec.store.clone();
        let hashed = cx.runtime().blocking(0, move || hashed(&held, unhashed)).await;
        let (units, files, linked) = hashed.map_err(|error| vec![store_error(&error)])?;
        diagnostics.extend(linked);
        let count = units.len();
        let toolchain = request.toolchain(cx, root).await?;
        let bundle = Bundle {
            target: request.target.clone().unwrap_or_else(|| toolchain.host.clone()),
            profile: exec.names.read().text(exec.units.profile).to_owned(),
            units,
            files,
            diagnostics,
        };
        report(cx, |report| {
            if let Some(tests) = &mut report.tests {
                tests.bundle = Some(bundle);
            }
        });
        Ok(count)
    }
}

/// SR5055 when the run units of `whole`, the plan of `sr test` with no selection, hold doctests or the cases of a `ui`
/// crate: they compile when they run, so a bundle holds none of them.
fn compiled(whole: &crate::plan::Units, names: &Interner) -> Option<Diagnostic> {
    let mut left: Vec<String> = Vec::new();
    for run_unit in runner::units(whole) {
        let u = &whole.units[run_unit.unit()];
        let (package, set) = (names.text(u.package), u.set.map(|set| names.text(set)));
        let named = match run_unit {
            runner::RunUnit::Doctests { .. } => format!("the doctests of `{package}`"),
            runner::RunUnit::Binary(_) if let Some(set) = set => format!("the ui crate `{set}` of `{package}`"),
            runner::RunUnit::Binary(_) => continue,
        };
        if !left.contains(&named) {
            left.push(named);
        }
    }
    let first = left.first()?;
    let mut warning = Diagnostic::warning(
        "SR5055",
        format!("the bundle holds no test that compiles when it runs, such as {first}"),
    )
    .help("run them with `sr test kind:doctest kind:ui` on a host that builds them");
    for named in &left {
        warning = warning.note(format!("it leaves out {named}"));
    }
    Some(warning)
}

/// A run unit before packaging hashes its files and build script outputs.
struct Unhashed {
    unit: bundle::RunUnit,
    named: String,
    files: Tree,
    trees: Vec<(String, PathBuf)>,
}

/// Each record of `unhashed`, with the digest of each file that it needs and of the note of its list in `store`, each
/// such file once, in the order of their digests, and SR0018 for each link of an output directory that a run unit
/// needs. It reads each file: the store records no digest of the bytes of a large artifact. A list with no note gives no
/// file: the run lists its cases.
fn hashed(
    store: &crate::store::Store,
    unhashed: Vec<Unhashed>,
) -> std::io::Result<(Vec<bundle::RunUnit>, Files, Vec<Diagnostic>)> {
    let (mut units, mut held, mut refused) = (Vec::new(), Vec::new(), Vec::new());
    for Unhashed {
        mut unit,
        named,
        files,
        trees,
    } in unhashed
    {
        let mut each = files;
        for (place, dir) in trees {
            let (files, links) = tree(&dir).map_err(|error| unread(&dir, &error))?;
            for link in links {
                let origin = if place.ends_with(".dSYM") {
                    "a packed debug bundle"
                } else {
                    "the output directory of a build script"
                };
                let message = format!("{named} needs the link `{place}/{link}` of {origin}");
                let help = "a bundle carries no link: write a copy of the file in place of the link, or run this test \
                            with `sr test` on a host that builds it";
                refused.push(Diagnostic::error("SR0018", message).help(help));
            }
            each.extend(
                (files.into_iter()).map(|(path, file, executable)| (format!("{place}/{path}"), file, executable)),
            );
        }
        for (place, file, executable) in each {
            let digest = crate::sys::fs::digest(&file).map_err(|error| unread(&file, &error))?;
            unit.files.push(File {
                place,
                digest,
                executable,
            });
            held.push((digest, Held::Path(file)));
        }
        if unit.harness == runner::Harness::Libtest.as_str()
            && unit.runner.is_none()
            && let Some(binary) = unit.files.iter().find(|file| file.place == unit.binary)
            && let Some(list) = store.note(crate::store::Notes::List, &runner::inventory(&binary.digest))
        {
            let digest = B3::of(&list);
            unit.inventory = Some(digest);
            held.push((digest, Held::Bytes(list)));
        }
        units.push(unit);
    }
    held.sort_by_key(|(digest, _)| *digest);
    held.dedup_by(|a, b| a.0 == b.0);
    Ok((units, held, refused))
}

/// Each file below a directory, with its path from the directory, its path, and whether it runs.
type Tree = Vec<(String, PathBuf, bool)>;

/// Each file below `dir`, in path order, then the path from `dir` of each link below it.
fn tree(dir: &Path) -> std::io::Result<(Tree, Vec<String>)> {
    let (mut files, mut links) = (Vec::new(), Vec::new());
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(next) = dirs.pop() {
        for entry in std::fs::read_dir(&next)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            let from = path.strip_prefix(dir).map(slashed).unwrap_or_default();
            if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_file() {
                let runs = executable(&entry.metadata()?);
                files.push((from, path, runs));
            } else if kind.is_symlink() {
                links.push(from);
            }
        }
    }
    files.sort();
    links.sort();
    Ok((files, links))
}

/// Writes the archive of `bundle`, whose files `files` names, into `out`: the manifest, then each file, which it copies
/// from the store with a check of its digest in the same pass. `Err` with the file of the
/// store that does not read or whose bytes changed, else an error of `out`.
pub fn write(
    bundle: &bundle::Bundle,
    files: Files,
    out: impl std::io::Write,
) -> Result<(), (Option<PathBuf>, std::io::Error)> {
    let unwritten = |error| (None, error);
    let mut archive = bundle::Archive::new(bundle, out).map_err(unwritten)?;
    for (digest, held) in files {
        match held {
            Held::Bytes(bytes) => archive
                .file(digest, (bytes.len() as u64, &mut &bytes[..]))
                .map_err(unwritten)?,
            Held::Path(path) => {
                let unread = |error| (Some(path.clone()), error);
                let opened = std::fs::File::open(&path).map_err(unread)?;
                let size = opened.metadata().map_err(unread)?.len();
                let mut read = Hashed {
                    inner: opened,
                    stream: B3Stream::default(),
                    failed: false,
                };
                let copied = archive.file(digest, (size, &mut read));
                match copied {
                    Err(error)
                        if read.failed
                            || matches!(
                                error.kind(),
                                std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::InvalidData
                            ) =>
                    {
                        return Err(unread(error));
                    }
                    Err(error) => return Err(unwritten(error)),
                    Ok(()) if read.stream.digest() != digest => {
                        return Err(unread(std::io::Error::other(
                            "its bytes changed while subrosa read them",
                        )));
                    }
                    Ok(()) => {}
                }
            }
        }
    }
    archive.finish().map(drop).map_err(unwritten)
}

fn unread(path: &Path, error: &std::io::Error) -> std::io::Error {
    std::io::Error::new(error.kind(), format!("cannot read `{}`: {error}", path.display()))
}

/// A reader that hashes each byte that it reads from `inner`, and keeps whether a read failed.
struct Hashed<R> {
    inner: R,
    stream: B3Stream,
    failed: bool,
}

impl<R: std::io::Read> std::io::Read for Hashed<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buffer).inspect_err(|_| self.failed = true)?;
        self.stream.update(&buffer[..read]);
        Ok(read)
    }
}

/// Whether the file of `metadata` runs: a mode bit of Unix.
#[cfg(unix)]
fn executable(metadata: &std::fs::Metadata) -> bool {
    std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o111 != 0
}

/// Whether the file of `metadata` runs: on Windows, its name says so, and the mode says nothing.
#[cfg(not(unix))]
const fn executable(_: &std::fs::Metadata) -> bool {
    false
}

/// Whether the rustc options `flags` link the standard library dynamically: their last `-C prefer-dynamic`, with no
/// value or a value of yes, as rustc reads them.
fn dynamic(flags: &[&str]) -> bool {
    let mut flags = flags.iter().copied();
    let mut dynamic = false;
    while let Some(flag) = flags.next() {
        let option = match flag {
            "-C" | "--codegen" => flags.next().unwrap_or_default(),
            flag => (flag.strip_prefix("-C"))
                .or_else(|| flag.strip_prefix("--codegen="))
                .unwrap_or_default(),
        };
        let (name, value) = option.split_once('=').unwrap_or((option, "yes"));
        if name == "prefer-dynamic" {
            dynamic = matches!(value, "yes" | "y" | "on" | "true");
        }
    }
    dynamic
}

/// A part of the program of a run unit: text, or the text before a symbol, the symbol, and the text after it.
enum Piece {
    Text(String),
    At(String, Symbol, String),
}

impl Piece {
    fn of(arg: Arg<'_>) -> Self {
        match arg {
            Arg::Text(text) => Self::Text(text.to_owned()),
            Arg::At { before, at, after } => Self::At(before.to_owned(), at, after.to_owned()),
        }
    }
}

/// A sink of the variables and the library directories of a program by their symbols, so a bundle names each path
/// from its base.
struct Symbols<'e> {
    exec: &'e Exec<'e>,
    vars: Vec<(String, Piece)>,
    args: Vec<Piece>,
}

impl Sink for Symbols<'_> {
    fn program(&mut self, _: Arg<'_>) {}

    fn dir(&mut self, _: Arg<'_>) {}

    fn arg(&mut self, arg: Arg<'_>) {
        self.args.push(Piece::of(arg));
    }

    fn var(&mut self, name: &str, value: Arg<'_>) {
        self.vars.push((name.to_owned(), Piece::of(value)));
    }

    fn found(&self, run: u32) -> Option<Arc<Found>> {
        self.exec.found(run)
    }
}

/// The directory below the target directory where a bundle places the output directory of each run of a build script
/// that a run unit names.
const OUTPUTS: &str = "bundle";

impl Exec<'_> {
    /// The record of the run unit `test`, with no file yet, from what it runs ([`Exec::describe`]) and the result key
    /// of each action of its unit in `covered`. SR0018 for each variable whose value names a path of this host that no
    /// other host holds, and for a binary that links the standard library dynamically: a bundle carries no library of
    /// the toolchain.
    fn unhashed(&self, test: usize, covered: &[super::Covered]) -> Result<Unhashed, Vec<Diagnostic>> {
        let described = self.describe(test);
        let unit = self.tests[test].unit();
        let u = &self.units.units[unit];
        let names = self.names.read();
        let named = runner::named(&described.package, &described.krate, described.kind);
        let help = "a bundle runs where no toolchain and no store are: run this test with `sr test` on a host that \
                    builds it, and bundle the other packages with `-p`";
        let mut refused = Vec::new();
        let flags: Vec<&str> = (self.units.codegen[u.codegen.index()].rustflags.iter())
            .map(|flag| names.text(*flag))
            .collect();
        if dynamic(&flags) {
            let message = format!("{named} links the standard library dynamically (`-C prefer-dynamic`)");
            refused.push(Diagnostic::error("SR0018", message).help(help));
        } else if let Some(library) = std::iter::once(unit)
            .chain(u.exes().map(|exe| exe.index()))
            .flat_map(|unit| self.dynamic(&self.units.units[unit].inputs))
            .map(|id| &self.units.units[id.index()])
            .find(|lib| !lib.crate_types.rust_archive(lib.kind))
        {
            let message = format!("{named} needs the Rust dynamic library `{}`", names.text(library.krate));
            refused.push(Diagnostic::error("SR0018", message).help(help));
        }
        let mut symbols = Symbols {
            exec: self,
            vars: Vec::new(),
            args: Vec::new(),
        };
        self.lowering.program(self.units, &names, unit, &mut symbols);
        let mut trees = Vec::new();
        let mut env = Vec::new();
        for (name, piece) in symbols.vars {
            match self.based(&names, piece, &mut trees) {
                Ok(Some(value)) => env.push((name, value)),
                Ok(None) => {}
                Err(what) => {
                    let message = format!("{named} takes `{name}`, which names {what} of this host");
                    refused.push(Diagnostic::error("SR0018", message).help(help));
                }
            }
        }
        // Each library directory of a run of a build script is an output directory that the bundle carries.
        let mut libraries = Vec::new();
        for piece in symbols.args {
            if let Ok(Some(Value {
                at: Some((Base::Target, place)),
                after,
                ..
            })) = self.based(&names, piece, &mut trees)
            {
                libraries.push(place + &after);
            }
        }
        if !refused.is_empty() {
            return Err(refused);
        }
        let from = |path: &Path, base: &Path| path.strip_prefix(base).map_or_else(|_| slashed(path), slashed);
        let mut files = Vec::new();
        for file in &described.places {
            let source = self.store.path(&file.source);
            let place = from(&file.path, &self.target);
            if file.program {
                files.push((place, source, true));
                continue;
            }
            match std::fs::symlink_metadata(&source) {
                Ok(entry) if entry.is_dir() => trees.push((place, source)),
                Ok(_) => files.push((place, source, false)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(vec![store_error(&unread(&source, &error))]),
            }
        }
        let runner = (described.run.runner.as_ref()).map(|(program, args)| (from(program, &self.root), args.clone()));
        let results =
            (covered.iter().find(|covered| covered.unit == u.id)).map_or_else(Vec::new, |covered| covered.keys.clone());
        let record = bundle::RunUnit {
            unit: u.id,
            package: described.package,
            krate: described.krate,
            kind: u.kind.as_str().to_owned(),
            harness: described.harness.as_str().to_owned(),
            features: u
                .features
                .iter()
                .map(|(feature, _)| names.text(*feature).to_owned())
                .collect(),
            dir: names.text(u.dir).to_owned(),
            binary: described
                .binary
                .as_deref()
                .map(|binary| from(binary, &self.target))
                .unwrap_or_default(),
            runner,
            files: Vec::new(),
            env,
            libraries,
            inventory: None,
            results,
            replaced: described.replaced,
            identities: described.identities,
        };
        Ok(Unhashed {
            unit: record,
            named,
            files,
            trees,
        })
    }

    /// The value of `piece` on the host that runs a bundle: a path from the root or from the target directory. An output
    /// directory of a run of a build script goes into `trees`, at its place below the target directory. `None` for a
    /// tool of the toolchain, which that host lacks, and `Err` names a path of this host that no other host holds.
    fn based(
        &self,
        names: &Interner,
        piece: Piece,
        trees: &mut Vec<(String, PathBuf)>,
    ) -> Result<Option<Value>, &'static str> {
        let (before, at, after) = match piece {
            Piece::Text(before) => {
                return Ok(Some(Value {
                    before,
                    at: None,
                    after: String::new(),
                }));
            }
            Piece::At(before, at, after) => (before, at, after),
        };
        let below = |path: &Path| match path.strip_prefix(&self.target) {
            Ok(place) => Ok((Base::Target, slashed(place))),
            Err(_) => Err("a binary outside its target directory"),
        };
        let at = match at {
            Symbol::Root => (Base::Root, String::new()),
            Symbol::Exe(unit) => below(&self.exe(names, unit))?,
            Symbol::File(unit) => below(&self.private(unit))?,
            Symbol::Output(run) => {
                let dir = self.dir(run as usize).ok_or("an output directory with no result")?;
                let name = Path::new(dir)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned());
                let place = format!("{OUTPUTS}/{}", name.unwrap_or_default());
                if !trees.iter().any(|(known, _)| *known == place) {
                    trees.push((place.clone(), self.store.path(dir)));
                }
                (Base::Target, place)
            }
            Symbol::Rustfmt | Symbol::Sysroot | Symbol::ToolchainCargo => return Ok(None),
            Symbol::ExternalRoot => return Err("a package outside the workspace"),
            Symbol::Store => return Err("the store"),
            Symbol::Cargo => return Err("subrosa"),
            Symbol::Rustc | Symbol::Rustdoc | Symbol::Clippy | Symbol::Collector => {
                return Err("a tool of the toolchain");
            }
            Symbol::Out
            | Symbol::Proof
            | Symbol::Link(_)
            | Symbol::Closure(_)
            | Symbol::SlotLinker
            | Symbol::Incremental
            | Symbol::Split
            | Symbol::Doc
            | Symbol::Jobs
            | Symbol::Scratch => return Err("a part of the build"),
        };
        Ok(Some(Value {
            before,
            at: Some(at),
            after,
        }))
    }
}

/// The run of the run units of a bundle on a host that runs no compile: an executor with no
/// action, whose run units are those of the bundle in the `Tests` of the `Report`. It places their files first. It reads
/// `Drift`, so each operation runs each test again. The value is an outcome with no action.
#[derive(Debug)]
pub(crate) struct Unbundled;

impl Query for Unbundled {
    const NAME: &'static str = "Unbundled";
    type Key = (Root, Request, (Mode, PathBuf));
    type Value = super::Outcome;

    async fn compute(cx: &mut Cx<'_>, key: &Self::Key) -> Result<super::Outcome, Failure> {
        let (root, request, (_, store)) = key;
        cx.get::<Drift>(&root.dir.to_path_buf()).await?;
        let mut bundled = None;
        report(cx, |report| {
            bundled = report.tests.as_mut().and_then(|tests| tests.bundled.take())
        });
        let none = super::Outcome {
            actions: Vec::new(),
            docs: Vec::new(),
            named: Box::default(),
        };
        let Some(Runnable { file, bundle, typed }) = bundled else {
            return Ok(none);
        };
        let units = crate::plan::Units::none(cx.intern(&bundle.profile)?);
        let lowering = crate::toolchain::Lowering::none(bundle.plan.toolchain);
        let tools = (PathBuf::new(), PathBuf::new(), false, String::new());
        let mut exec = super::scope(cx, (root, request, store), (&units, &lowering), tools).await?;
        exec.foreign = foreign(Some(&bundle.target));
        let (target, held, records) = (exec.target.clone(), exec.store.clone(), bundle.units.clone());
        let placed = cx
            .runtime()
            .blocking(0, move || unpack(&file, &records, (&target, &held)))
            .await;
        placed.map_err(|error| vec![error])?;
        exec.scheduled = (bundle.units.iter())
            .map(|unit| scheduled(&exec, &bundle, unit))
            .collect();
        exec.bundled = typed.into_iter().zip(bundle.units).collect();
        runner::run_tests(cx, (root, request), &mut exec, None).await?;
        Ok(none)
    }
}

/// The bundle of `sr test --run-bundle`: its file, its manifest, and what runs the cases of each of its run units and
/// the kind of its crate, in the order of the run units.
#[derive(Clone, Debug)]
pub struct Runnable {
    /// The file of the bundle.
    pub file: PathBuf,
    /// Its manifest.
    pub bundle: bundle::Bundle,
    typed: Vec<(runner::Harness, CrateKind)>,
}

impl Runnable {
    /// The bundle in the file `file`, whose manifest `read` reads up to the end of its first entry. `Err` names why it
    /// is not intact, or why it does not read: a manifest that is not intact, a harness that no bundle holds, or a kind
    /// that no crate has.
    ///
    /// # Errors
    ///
    /// Why the bundle is not intact.
    pub fn read(file: PathBuf, read: &mut impl std::io::Read) -> Result<Self, String> {
        let (mut reader, mut buffer, mut manifest) = (bundle::Unbundle::default(), vec![0; 1 << 16], None);
        while manifest.is_none() {
            let count = read.read(&mut buffer).map_err(|error| error.to_string())?;
            let mut take = |part: bundle::Part<'_>| {
                if let bundle::Part::Manifest(read) = part {
                    manifest = Some(*read);
                }
            };
            if count == 0 {
                reader.finish(&mut take)?;
                break;
            }
            reader.read(&buffer[..count], &mut take)?;
        }
        let bundle = manifest.ok_or_else(|| "it holds no manifest".to_owned())?;
        let typed = bundle.units.iter().map(typed).collect::<Result<_, String>>()?;
        Ok(Self { file, bundle, typed })
    }

    /// The bundle with only the run units of `selected`, or each one with `None`.
    #[must_use]
    pub fn only(&self, selected: Option<&[B3]>) -> Self {
        let taken = |unit: &bundle::RunUnit| selected.is_none_or(|selected| selected.contains(&unit.unit));
        let (typed, units) = (self.typed.iter().zip(&self.bundle.units))
            .filter(|(_, unit)| taken(unit))
            .map(|(typed, unit)| (*typed, unit.clone()))
            .unzip();
        Self {
            file: self.file.clone(),
            bundle: bundle::Bundle {
                units,
                ..self.bundle.clone()
            },
            typed,
        }
    }
}

/// What runs the cases of the run unit `unit` of a bundle, and the kind of its crate. `Err` names a harness that no
/// bundle holds, or a kind that no crate has.
fn typed(unit: &bundle::RunUnit) -> Result<(runner::Harness, CrateKind), String> {
    let harness = match unit.harness.as_str() {
        "libtest" => runner::Harness::Libtest,
        "custom" => runner::Harness::Custom,
        other => {
            return Err(format!(
                "its run unit `{}` has the harness `{other}`, which no bundle holds",
                unit.krate
            ));
        }
    };
    let kind = (CrateKind::ALL.into_iter()).find(|kind| kind.as_str() == unit.kind);
    let kind = kind.ok_or_else(|| {
        format!(
            "its run unit `{}` has the kind `{}`, which no crate has",
            unit.krate, unit.kind
        )
    })?;
    Ok((harness, kind))
}

/// SR5054: the bundle `file` is not intact, for the reason `why`.
#[must_use]
pub fn not_intact(file: &Path, why: &str) -> Diagnostic {
    Diagnostic::error(
        "SR5054",
        format!("the bundle `{}` is not intact: {why}", file.display()),
    )
    .help("give each host the whole file of one `sr test --bundle`")
}

/// Places each file of the run units `units` of the bundle `archive` below the target directory `target`, and notes the
/// list of each libtest binary in `store`. It reads the archive once, and hashes only the
/// files that `units` need. SR5054 for a bundle that is not intact: an archive that does not read, a file whose bytes
/// give another digest, or a file that a run unit needs and the bundle does not hold. SR5013 for a place that subrosa
/// cannot write.
fn unpack(
    archive: &Path,
    units: &[bundle::RunUnit],
    (target, store): (&Path, &crate::store::Store),
) -> Result<(), Diagnostic> {
    let mut placing = Placing {
        places: FastMap::default(),
        lists: FastMap::default(),
        held: None,
        failed: None,
        store,
    };
    for unit in units {
        for file in &unit.files {
            let place = (below(target, &file.place), file.executable);
            placing.places.entry(file.digest).or_default().push(place);
        }
        let binary = unit.files.iter().find(|file| file.place == unit.binary);
        if let (Some(list), Some(binary)) = (unit.inventory, binary) {
            placing.lists.insert(list, runner::inventory(&binary.digest));
        }
    }
    let wanted = (placing.places.keys().chain(placing.lists.keys())).copied().collect();
    let intact = |why: String| not_intact(archive, &why);
    let mut file = std::fs::File::open(archive).map_err(|error| intact(error.to_string()))?;
    let (mut reader, mut buffer) = (bundle::Unbundle::only(wanted), vec![0; 1 << 16]);
    loop {
        let read = std::io::Read::read(&mut file, &mut buffer).map_err(|error| intact(error.to_string()))?;
        let mut sink = |part: bundle::Part<'_>| placing.part(part);
        let read = match read {
            0 => reader.finish(&mut sink).map(|()| 0),
            read => reader.read(&buffer[..read], &mut sink).map(|()| read),
        };
        let read = match (read, placing.failed.take()) {
            (_, Some((path, error))) => Err(unwritten(&path, &error)),
            (Err(why), None) => Err(intact(why)),
            (Ok(read), None) => Ok(read),
        };
        match read {
            Err(error) => {
                placing.discard();
                return Err(error);
            }
            Ok(0) => break,
            Ok(_) => {}
        }
    }
    placing.put();
    if let Some((path, error)) = placing.failed {
        return Err(unwritten(&path, &error));
    }
    match placing.places.keys().next() {
        Some(digest) => Err(intact(format!("it holds no file `{digest}` that a run unit needs"))),
        None => Ok(()),
    }
}

/// SR5013: the file `path` in `target/` cannot be written: a final file, a file of a bundle, or an output of a
/// verification.
pub(super) fn unwritten(path: &Path, error: &std::io::Error) -> Diagnostic {
    Diagnostic::error("SR5013", format!("cannot write `{}`: {error}", path.display()))
}

/// The path `path` of a bundle, with `/` between its parts, below the directory `base`, with the separator of this host.
fn below(base: &Path, path: &str) -> PathBuf {
    (path.split('/').filter(|part| !part.is_empty())).fold(base.to_path_buf(), |dir, part| dir.join(part))
}

/// The files of a bundle that a run needs, as the archive gives them: the places of each file by its digest, the key
/// of the list note of each list, the file that the archive gives now, and the first place that subrosa could not
/// write. A file goes to a temporary file beside its first place, and to its places once the reader checked its digest.
/// A list stays in memory: it is small, and it becomes a note of the store.
struct Placing<'s> {
    places: FastMap<B3, Vec<(PathBuf, bool)>>,
    lists: FastMap<B3, String>,
    held: Option<Arriving>,
    failed: Option<(PathBuf, std::io::Error)>,
    store: &'s crate::store::Store,
}

/// The file that the archive gives now: its digest, its temporary file beside its first place, and its bytes for a list.
struct Arriving {
    digest: B3,
    part: Option<(PathBuf, std::fs::File)>,
    list: Option<Vec<u8>>,
}

impl Placing<'_> {
    /// Takes the next part of the archive. The reader checked the digest of the file before it, so that file goes to
    /// its places.
    fn part(&mut self, part: bundle::Part<'_>) {
        if self.failed.is_some() {
            return;
        }
        match part {
            bundle::Part::Manifest(_) => {}
            bundle::Part::File(digest) => {
                self.put();
                let first = (self.places.get(&digest))
                    .and_then(|places| places.first())
                    .map(|(path, _)| path.clone());
                let part = match first.map(|first| (temporary(&first), first)) {
                    Some((Ok(opened), _)) => Some(opened),
                    Some((Err(error), first)) => {
                        self.failed = Some((first, error));
                        None
                    }
                    None => None,
                };
                let list = self.lists.contains_key(&digest).then(Vec::new);
                self.held = Some(Arriving { digest, part, list });
            }
            bundle::Part::Data(bytes) => {
                let Some(held) = &mut self.held else { return };
                if let Some(list) = &mut held.list {
                    list.extend_from_slice(bytes);
                }
                if let Some((path, file)) = &mut held.part
                    && let Err(error) = std::io::Write::write_all(file, bytes)
                {
                    self.failed = Some((path.clone(), error));
                }
            }
        }
    }

    /// Removes the temporary file of the held file, whose digest the reader did not check.
    fn discard(&mut self) {
        if let Some(Arriving {
            part: Some((temporary, file)),
            ..
        }) = self.held.take()
        {
            drop(file);
            // The reader already refused the bundle. The temporary file has no reader.
            drop(std::fs::remove_file(temporary));
        }
    }

    /// Moves the held file, whose digest the reader checked, to each of its places, and notes it as a list.
    fn put(&mut self) {
        let Some(Arriving { digest, part, list }) = self.held.take() else {
            return;
        };
        let places = self.places.remove(&digest).unwrap_or_default();
        if let (Some((temporary, file)), Some(((first, executable), rest))) = (part, places.split_first()) {
            drop(file);
            // Each other place gets a copy, then the first place gets the temporary file.
            let copied = |path: &Path, executable: bool| {
                std::fs::create_dir_all(path.parent().unwrap_or(path))?;
                std::fs::copy(&temporary, path)?;
                runnable(path, executable)
            };
            let placed = (rest.iter())
                .try_for_each(|(path, executable)| copied(path, *executable).map_err(|error| (path.clone(), error)))
                .and_then(|()| {
                    let moved = runnable(&temporary, *executable).and_then(|()| std::fs::rename(&temporary, first));
                    moved.map_err(|error| (first.clone(), error))
                });
            if let Err(failed) = placed {
                // Report the placement error. This temporary copy can be removed with the failed bundle.
                drop(std::fs::remove_file(&temporary));
                self.failed = Some(failed);
            }
        }
        if let (Some(key), Some(list)) = (self.lists.remove(&digest), list) {
            self.store.write_note(crate::store::Notes::List, &key, &list);
        }
    }
}

/// A new temporary file beside the place `path`, and its path. It makes the directory of the place.
fn temporary(path: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(std::io::Error::other("its place names no file"));
    };
    std::fs::create_dir_all(dir)?;
    let temporary = dir.join(format!(".{}.part", name.to_string_lossy()));
    let file = std::fs::File::create(&temporary)?;
    Ok((temporary, file))
}

#[cfg(unix)]
fn runnable(path: &Path, executable: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    match executable {
        true => std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)),
        false => Ok(()),
    }
}

/// On Windows, a file runs by its name, so it takes no mode.
#[cfg(not(unix))]
const fn runnable(_: &Path, _: bool) -> std::io::Result<()> {
    Ok(())
}

/// How the work of each run unit of `units` ended in the run of a bundle that reported `report`: its run,
/// and the result keys of its unit on the host that built it.
pub(crate) fn ended(units: &[bundle::RunUnit], report: &Report) -> Vec<super::Covered> {
    let ran = report.tests.iter().flat_map(|tests| &tests.ran);
    (units.iter().enumerate())
        .map(|(at, unit)| {
            let tested = ran.clone().find(|(test, _)| *test == at).map(|(_, tested)| tested);
            super::Covered {
                unit: unit.unit,
                end: tested.map(|tested| match tested.failed() {
                    true => End::Failed,
                    false => End::Ran,
                }),
                keys: unit.results.clone(),
                micros: tested.map_or(0, |tested| tested.granted),
            }
        })
        .collect()
}

/// What the scheduler reads of the run unit `unit` of `bundle` on this host: no need, its unit of work, and the
/// history key of this workspace.
fn scheduled(exec: &Exec<'_>, bundle: &bundle::Bundle, unit: &bundle::RunUnit) -> runner::Scheduled {
    let features = unit.features.join(",");
    let history = [
        &unit.package,
        &unit.krate,
        &unit.kind,
        &unit.harness,
        &bundle.target,
        &bundle.profile,
        &features,
    ];
    runner::Scheduled {
        krate: unit.krate.clone(),
        needs: Vec::new(),
        fixtures: Vec::new(),
        admission: crate::format::admission::Unit {
            key: unit.unit,
            work: crate::format::admission::Work::Test,
        },
        history: runner::history_key(&exec.workspace, history.map(String::as_str)),
    }
}

impl Exec<'_> {
    /// What the run unit `unit` of a bundle runs on this host: each path from the root or the target directory of this
    /// host, and no tool of a toolchain. Its files are in their places.
    pub(super) fn unbundled(
        &self,
        ((harness, kind), unit): &((runner::Harness, CrateKind), bundle::RunUnit),
    ) -> runner::Described {
        let binary = below(&self.target, &unit.binary);
        let program_of = |program: &str| match Path::new(program).is_absolute() {
            true => PathBuf::from(program),
            false => below(&self.root, program),
        };
        let runner = (unit.runner.as_ref()).map(|(program, args)| (program_of(program), args.clone()));
        let (program, args) = match &runner {
            Some((program, args)) => {
                let args = args.iter().map(OsString::from).chain([binary.clone().into_os_string()]);
                (program.clone(), args.collect())
            }
            None => (binary.clone(), Vec::new()),
        };
        let value = |value: &Value| {
            let mut text = OsString::from(&value.before);
            if let Some((base, path)) = &value.at {
                let base = match base {
                    Base::Root => &self.root,
                    Base::Target => &self.target,
                };
                text.push(below(base, path));
            }
            text.push(&*super::action::native(&value.after));
            text
        };
        let env = (self.entries.iter().cloned())
            .chain(unit.env.iter().map(|(name, at)| (OsString::from(name), value(at))))
            .collect();
        let libraries = (unit.libraries.iter().map(|library| below(&self.target, library)))
            .chain([self.target.clone()])
            .collect();
        let spec =
            crate::sys::process::ProcessSpec::new(program.clone(), args, Vec::new(), below(&self.root, &unit.dir));
        runner::Described {
            harness: *harness,
            package: unit.package.clone(),
            krate: unit.krate.clone(),
            kind: *kind,
            set: None,
            spec,
            run: super::Run {
                path: program,
                env,
                libraries,
                tools: None,
                runner,
            },
            places: Vec::new(),
            binary: Some(binary),
            replaced: unit.replaced.clone(),
            one: (*harness == runner::Harness::Custom).then(|| unit.krate.clone()),
            identities: unit.identities.clone(),
            case: None,
            corpus: None,
            committed: runner::corpus(&self.root, &unit.dir, &unit.krate),
            fingerprint: None,
            project: None,
            scratch: None,
        }
    }
}
