//! The Cargo view of build-time code: subrosa as `$CARGO` answers `metadata`, `locate-project`, and
//! `--version` from the resolved view, as Cargo 1.101 answers them.

use std::{
    borrow::Cow,
    collections::{BTreeSet, hash_map::Entry},
    ffi::OsString,
    fmt::Write as _,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

use super::read::{Bind, Dep, Files, Package, Record, Target, View, places, read};

pub(crate) mod export;
mod features;
use crate::{
    diagnostic::{Diagnostic, Severity},
    exec::Named,
    format::{
        json::Writer,
        lock::{Lock, cargo::without_commit},
        semver::{Bucket, Version, VersionReq},
        toml,
    },
    model::hash::FastMap,
    project::{CrateKind, DepClass, Source, between},
    sys::fs::normal,
};
use features::Selection;

/// A question of build-time code that subrosa answers.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Ask {
    /// `metadata` lists the packages and edges that the selected features reach.
    /// With `--no-deps`, it lists only workspace members. `at` names the current package directory relative to the root.
    Metadata {
        deps: bool,
        at: String,
        selection: Selection,
    },
    /// `locate-project`: the manifest of the package at `at`, or of the root for `None`. `workspace` asks for that of the
    /// workspace: the crate itself for one of a registry, the root of its repository for one of git, else the root.
    /// `plain` gives the path alone.
    Locate {
        workspace: bool,
        plain: bool,
        at: Option<String>,
    },
    /// `--version`.
    Version,
}

impl Ask {
    /// The question that `args` ask in the working directory `cwd`, when subrosa answers it from `view`.
    ///
    /// # Errors
    ///
    /// Why subrosa does not answer `args`: a command or an option that it does not answer, or a place outside the project.
    pub(crate) fn parse(args: &[&str], cwd: &Path, view: &View) -> Result<Self, String> {
        let (ask, manifest) = Self::arguments(args)?;
        ask.at(manifest, cwd, view)
    }

    pub(crate) fn arguments<'a>(args: &[&'a str]) -> Result<(Self, Option<&'a str>), String> {
        let mut args = args.iter().copied();
        let (mut command, mut deps, mut workspace, mut plain, mut manifest) = (None, true, false, false, None);
        let mut selection = Selection::default();
        while let Some(arg) = args.next() {
            let (option, inline) = match arg.split_once('=') {
                Some((option, value)) if option.starts_with("--") => (option, Some(value)),
                _ => (arg, None),
            };
            let mut value = || (inline.or_else(|| args.next())).ok_or_else(|| format!("`{option}` takes a value"));
            match (command, option) {
                (None, "--version" | "-V") => command = Some("version"),
                (None, "metadata" | "locate-project" | "version") => command = Some(option),
                (_, "--offline" | "--locked" | "--frozen" | "-q" | "--quiet") => {}
                (Some("metadata" | "locate-project"), "-v" | "-vv" | "--verbose") => {}
                (_, "--color") => {
                    value()?;
                }
                (Some("metadata" | "locate-project"), "--manifest-path") => manifest = Some(value()?),
                (Some("metadata"), "--format-version") if value()? == "1" => {}
                (Some("metadata"), "--no-deps" | "--all-features" | "--no-default-features") if inline.is_some() => {
                    return Err(format!("`{option}` takes no value"));
                }
                (Some("metadata"), "--no-deps") => deps = false,
                (Some("metadata"), "--all-features") => selection.all = true,
                (Some("metadata"), "--no-default-features") => selection.no_default = true,
                (Some("metadata"), "--features" | "-F") => {
                    let list = value()?;
                    if inline.is_none() && list.starts_with('-') {
                        return Err(format!("`{option}` takes a feature list"));
                    }
                    selection.extend(list)?;
                }
                (Some("metadata"), short) if short.starts_with("-F") => {
                    let list = short.strip_prefix("-F").unwrap_or(short);
                    selection.extend(list.strip_prefix('=').unwrap_or(list))?;
                }
                (Some("locate-project"), "--workspace") => workspace = true,
                (Some("locate-project"), "--message-format") => match value()? {
                    "json" => plain = false,
                    "plain" => plain = true,
                    other => return Err(format!("`--message-format` takes `json` or `plain`, not `{other}`")),
                },
                (None, _) => return Err(ANSWERED.to_owned()),
                (Some(command), _) => return Err(format!("subrosa answers no `{arg}` of `cargo {command}`")),
            }
        }
        let ask = match command.ok_or_else(|| ANSWERED.to_owned())? {
            "metadata" => Self::Metadata {
                deps,
                at: String::new(),
                selection: if deps { selection } else { Selection::default() },
            },
            "locate-project" => Self::Locate {
                workspace,
                plain,
                at: (!workspace).then(String::new),
            },
            _ => Self::Version,
        };
        Ok((ask, manifest))
    }

    pub(crate) fn at(mut self, manifest: Option<&str>, cwd: &Path, view: &View) -> Result<Self, String> {
        if self == Self::Version {
            return Ok(self);
        }
        let dir = match manifest {
            Some(manifest) => {
                let path = cwd.join(manifest);
                (path.file_name() == Some("Cargo.toml".as_ref()))
                    .then(|| path.parent().map(Path::to_path_buf))
                    .flatten()
                    .ok_or_else(|| format!("`--manifest-path` names no `Cargo.toml`: `{manifest}`"))?
            }
            None => cwd.to_path_buf(),
        };
        let place = relative(&view.store, &dir).filter(|_| !view.store.as_os_str().is_empty());
        // The run of a build script goes on the private copy of its package, which answers as its tree.
        let tree = place
            .as_deref()
            .map(|place| crate::toolchain::lower::copied(place).unwrap_or_else(|| place.to_owned()));
        let dir = match (tree, manifest) {
            // A tree answers as a package of its own.
            (Some(tree), _) if view.packages.iter().any(|package| package.tree && package.dir == tree) => {
                format!("{STORE}{tree}")
            }
            // Cargo keeps the program and the output of a build script below the root.
            (Some(made), None) if made.starts_with("out/") => String::new(),
            (_, None) => relative(&view.root, &dir).map(|at| current(view, &at)).ok_or_else(|| {
                format!(
                    "the current directory `{}` is outside the project at `{}`",
                    dir.display(),
                    view.root.display()
                )
            })?,
            (_, Some(_)) => relative(&view.root, &dir)
                .filter(|at| at.is_empty() || view.packages.iter().any(|p| p.member && p.dir == *at))
                .ok_or_else(|| {
                    format!(
                        "`{}` is no package of the project at `{}`",
                        dir.display(),
                        view.root.display()
                    )
                })?,
        };
        match &mut self {
            Self::Metadata { at, .. } | Self::Locate { at: Some(at), .. } => *at = dir,
            Self::Locate { at, .. } if dir.starts_with(STORE) => *at = Some(dir),
            _ => {}
        }
        Ok(self)
    }

    /// A stored tree needs the locked view even when the caller omits its dependencies.
    pub(super) fn workspace_query(query: &str) -> bool {
        let (args, at) = query.split_once(" in ").unwrap_or((query, ""));
        !at.starts_with(STORE) && (args.starts_with("cargo locate-project ") || args.ends_with(" --no-deps"))
    }

    /// The question of the canonical text `query`, which [`Ask::text`] gives, in the project of `view`.
    pub(crate) fn of(query: &str, view: &View) -> Option<Self> {
        let (args, at) = query.split_once(" in ").unwrap_or((query, ""));
        let args: Vec<&str> = args.strip_prefix("cargo ")?.split(' ').collect();
        let dir = at
            .strip_prefix(STORE)
            .map_or_else(|| view.root.join(at), |tree| view.store.join(tree));
        Self::parse(&args, &dir, view).ok()
    }

    /// Whether the answer to the canonical text `query` holds the path of the checkout.
    pub(crate) fn names_checkout(query: &str) -> bool {
        query != VERSION && !query.split_once(" in ").is_some_and(|(_, at)| at.starts_with(STORE))
    }

    /// The canonical text of the question: a command of Cargo, with ` in <dir>` when the answer depends on the
    /// current package. An observed set names the answer by it.
    pub(crate) fn text(&self) -> String {
        let at = |at: Option<&str>| match at {
            Some("") => " in .".to_owned(),
            Some(dir) => format!(" in {dir}"),
            None => String::new(),
        };
        match self {
            Self::Metadata {
                deps,
                at: dir,
                selection,
            } => {
                let mut query = String::from("cargo metadata --format-version 1");
                if !deps {
                    query.push_str(" --no-deps");
                }
                if selection.all {
                    query.push_str(" --all-features");
                }
                if selection.no_default {
                    query.push_str(" --no-default-features");
                }
                let mut names = selection.names.iter();
                if let Some(first) = names.next() {
                    query.push_str(" --features=");
                    query.push_str(first);
                    for name in names {
                        query.push(',');
                        query.push_str(name);
                    }
                }
                query.push_str(&at(Some(dir)));
                query
            }
            Self::Locate {
                workspace,
                plain,
                at: dir,
            } => {
                let workspace = if *workspace { " --workspace" } else { "" };
                let format = if *plain { "plain" } else { "json" };
                format!(
                    "cargo locate-project{workspace} --message-format {format}{}",
                    at(dir.as_deref())
                )
            }
            Self::Version => VERSION.to_owned(),
        }
    }
}

/// The name of `sr` as `$CARGO`: its path with `./.` before the file. Each system takes it as the same file, and no
/// person writes it. So [`as_cargo`] knows a program that starts `env!("CARGO")`.
pub(crate) fn name(sr: &Path) -> PathBuf {
    sr.with_file_name("./.").join(sr.file_name().unwrap_or_default())
}

/// A test or a program that starts `env!("CARGO")` after its build gets the Cargo of its `CARGO`, as `cargo test` and
/// `cargo run` give it, or that of `PATH`. Returns the exit code when it does not start.
#[must_use]
pub fn as_cargo(args: &[OsString]) -> Option<u8> {
    let program = std::env::args_os().next()?;
    let text = program.to_string_lossy();
    let named = text.rsplit(std::path::is_separator).skip(1).take(2).eq([".", "."]);
    if !named || std::env::var_os(crate::exec::CARGO_REPORT).is_some() {
        return None;
    }
    let cargo = std::env::var_os("CARGO").filter(|cargo| *cargo != program);
    let mut command = std::process::Command::new(cargo.unwrap_or_else(|| "cargo".into()));
    command.args(args);
    let cargo = command.get_program().display().to_string();
    let error = crate::sys::process::replace(command);
    writeln!(io::stderr(), "error: cannot start `{cargo}`: {error}").unwrap_or_default();
    Some(1)
}

/// subrosa as `$CARGO`, when `SUBROSA_CARGO_REPORT` names the report of an action. It answers `args` from the facts beside
/// the report, and appends `+<query>` to the report. The Cargo of the toolchain takes each other command in the place of
/// this process (`SUBROSA_TOOLCHAIN_CARGO`), so a library that builds through `$CARGO` works as under Cargo. A query of a
/// view that lacks a source of the lock appends `-`. The build then starts its action again with each source, so this run
/// gets the cause and exit code 1. Returns the exit code.
#[must_use]
pub fn serve(args: &[OsString]) -> Option<u8> {
    let report = PathBuf::from(std::env::var_os(crate::exec::CARGO_REPORT)?);
    let answered = answered(args, &report);
    let line = match &answered {
        Ok(ask) => format!("+{}\n", ask.text()),
        Err(cause) if cause.ends_with(NEEDS_SOURCES) => {
            writeln!(io::stderr(), "error: {cause}").unwrap_or_default();
            "-\n".to_owned()
        }
        Err(_) => {
            let cargo = std::env::var_os(crate::exec::TOOLCHAIN_CARGO).unwrap_or_default();
            let mut command = std::process::Command::new(&cargo);
            // Cargo gives its own `CARGO` to each program that it starts, and the facts of this action are of no other one.
            command.args(args).env("CARGO", &cargo);
            for name in [
                crate::exec::CARGO_REPORT,
                crate::exec::TOOLCHAIN_CARGO,
                crate::exec::BUILD_FACTS,
            ] {
                command.env_remove(name);
            }
            let error = crate::sys::process::replace(command);
            writeln!(io::stderr(), "error: cannot start `{}`: {error}", cargo.display()).unwrap_or_default();
            return Some(1);
        }
    };
    let file = std::fs::OpenOptions::new().create(true).append(true).open(report);
    file.and_then(|mut file| file.write_all(line.as_bytes()))
        .unwrap_or_default();
    Some(u8::from(answered.is_err()))
}

/// Writes the answer to `args` from the facts beside `report` to stdout. Gives the question.
///
/// # Errors
///
/// Why subrosa does not answer `args`.
fn answered(args: &[OsString], report: &Path) -> Result<Ask, String> {
    let _reservation = crate::sys::rt::cargo_reservation()
        .map_err(|error| format!("cannot use the inherited CPU reservation: {error}"))?;
    let args: Option<Vec<&str>> = args.iter().map(|arg| arg.to_str()).collect();
    let (ask, manifest) = Ask::arguments(&args.ok_or("an argument is not UTF-8")?)?;
    let facts = report.with_file_name("facts");
    let unread = |cause: String| format!("cannot read the facts of the action, `{}`: {cause}", facts.display());
    let view = match ask {
        Ask::Version => std::fs::File::open(&facts).and_then(super::read::toolchain),
        _ => std::fs::read_to_string(&facts).map(|text| match ask {
            Ask::Metadata { .. } => read(&text),
            _ => places(&text),
        }),
    }
    .map_err(|error| unread(error.to_string()))?
    .ok_or_else(|| unread("they are not facts of subrosa".to_owned()))?;
    let ask = if ask == Ask::Version {
        ask
    } else {
        let cwd = std::env::current_dir().map_err(|error| format!("cannot read the current directory: {error}"))?;
        if manifest.is_none()
            && let Some(at) = relative(&view.root, &cwd)
        {
            // Cargo takes the nearest manifest. Below the package that holds this directory, it is of another project.
            let package = current(&view, &at);
            let mut below = (Path::new(&at).ancestors()).take_while(|dir| *dir != Path::new(&package));
            if below.any(|dir| view.root.join(dir).join("Cargo.toml").is_file()) {
                return Err(ANSWERED.to_owned());
            }
        }
        let mut ask = ask.at(manifest, &cwd, &view)?;
        // Clippy runs at the workspace root. Its package can belong to a separate Cargo workspace.
        if manifest.is_none()
            && let Ask::Metadata { deps: false, at, .. } = &mut ask
            && at.is_empty()
            && std::env::var_os("CLIPPY_CONF_DIR").is_some()
            && let Some(dir) = std::env::var_os("CARGO_MANIFEST_DIR")
            && let Some(relative) = relative(&view.root, Path::new(&dir))
            && view.packages.iter().any(|p| p.separate && p.dir == relative)
        {
            *at = relative;
        }
        ask
    };
    let text = answer(&view, &ask, &view.root)?;
    let printed = io::stdout().lock().write_all(text.as_bytes());
    printed.map_err(|error| format!("cannot write the answer: {error}"))?;
    Ok(ask)
}

/// The canonical observation of the selected toolchain release.
pub(super) const VERSION: &str = "cargo --version";

/// The answer of the selected toolchain to `$CARGO --version`.
pub(super) fn version(release: impl std::fmt::Display) -> String {
    format!("cargo {release}\n")
}

/// The answer to `ask` from `view`, with `root` as the root.
///
/// # Errors
///
/// Full metadata needs the requested features and the source tree of each reachable dependency.
pub(crate) fn answer(view: &View, ask: &Ask, root: &Path) -> Result<String, String> {
    match ask {
        Ask::Version => Ok(version(&view.release)),
        Ask::Locate { workspace, plain, at } => {
            let at = at.as_deref().unwrap_or_default();
            let above = (at.strip_prefix(STORE).filter(|_| *workspace))
                .and_then(|tree| (view.packages.iter()).find(|package| package.tree && package.dir == tree))
                .and_then(|package| package.workspace.as_deref());
            let dir = above.map_or_else(|| location(view, at, root), |above| view.store.join(above));
            let manifest = normal(&dir.join("Cargo.toml")).display().to_string();
            Ok(match plain {
                true => format!("{manifest}\n"),
                false => {
                    let mut w = Writer::new();
                    w.object_start();
                    w.key("root");
                    w.string(&manifest);
                    w.object_end();
                    format!("{}\n", w.text())
                }
            })
        }
        Ask::Metadata { deps, at, selection } => metadata(view, *deps, at, selection, root),
    }
}

/// The answer of `metadata`: each member, or with `deps` each package and the resolve, whose root is the package at
/// `at`. At the root, the workspace selects its default members. A member selects itself. A tree at `at`
/// answers as a workspace of its own with `--no-deps`. Full metadata needs a source tree for every reachable dependency.
fn metadata(view: &View, deps: bool, at: &str, selection: &Selection, root: &Path) -> Result<String, String> {
    if deps && view.unresolved {
        return Err("full Cargo metadata requires a resolved dependency graph".to_owned());
    }
    let lone = match at.strip_prefix(STORE) {
        Some(tree) if !deps => Some(
            (view.packages.iter())
                .find(|package| package.tree && package.dir == tree)
                .ok_or_else(|| format!("the view holds no tree at `{tree}`"))?,
        ),
        Some(tree) => return Err(format!("`cargo metadata` of the tree `{tree}` takes `--no-deps`")),
        None if !deps => view
            .packages
            .iter()
            .find(|package| package.separate && package.dir == at),
        None => None,
    };
    let lookup = Lookup::of(view);
    let graph = deps.then(|| features::graph(view, &lookup, selection)).transpose()?;
    let mut packages: Vec<(&Package, String)> = match lone {
        Some(package) => vec![(package, id(view, &lookup, package, root))],
        None => (view.packages.iter())
            .filter(|package| {
                (package.member && (deps || !package.separate))
                    || graph
                        .as_ref()
                        .is_some_and(|graph| graph.contains_key(&features::key(package)))
            })
            .map(|package| (package, id(view, &lookup, package, root)))
            .collect(),
    };
    // A lone package is the one package.
    let members: Vec<String> = (packages.iter())
        .filter(|(package, _)| lone.is_some() || package.member)
        .map(|(_, id)| id.clone())
        .collect();
    let current = (view.packages.iter()).find(|package| package.member && package.dir == at);
    let current = current.map(|package| id(view, &lookup, package, root));
    let defaults = if at.is_empty() {
        packages
            .iter()
            .filter(|(package, _)| view.default_member(package))
            .map(|(_, id)| id.clone())
            .collect()
    } else {
        current.clone().map_or_else(|| members.clone(), |id| vec![id])
    };
    let workspace = lone.map_or_else(|| root.to_path_buf(), |package| place(view, package, root));
    // With its dependencies, Cargo gives each package in the order of its ID: by name, version, and source.
    if deps {
        packages.sort_by_cached_key(|(package, id)| order(package, id));
    }
    let mut w = Writer::new();
    w.object_start();
    w.key("packages");
    w.array_start();
    for (package, id) in &packages {
        package_value(&mut w, (view, &lookup), (package, id), root);
    }
    w.array_end();
    for (key, ids) in [
        ("workspace_members", &members),
        ("workspace_default_members", &defaults),
    ] {
        w.key(key);
        w.strings(ids);
    }
    w.key("resolve");
    match graph {
        Some(graph) => resolve(&mut w, (view, &lookup), &packages, &graph, current.as_deref(), root),
        None => w.null(),
    }
    w.key("target_directory");
    w.display(workspace.join("target").display());
    w.key("version");
    w.u64(1);
    w.key("workspace_root");
    w.display(workspace.display());
    w.key("metadata");
    match view.metadata.as_ref().filter(|_| lone.is_none()) {
        Some(metadata) => w.raw(metadata),
        None => w.null(),
    }
    w.object_end();
    let mut text = w.finish();
    text.push('\n');
    Ok(text)
}

/// The prefix of the place of a tree in the canonical text of a question: the store, so each store asks the same.
const STORE: &str = "{store}/";

/// The cause of a command of Cargo that subrosa as `$CARGO` does not answer: it answers only `metadata`, `locate-project`,
/// and `--version`.
const ANSWERED: &str = "subrosa answers only the queries of Cargo";

/// Cargo metadata requests the source of a package that has a lock binding.
pub(crate) const NEEDS_SOURCES: &str = "Run `sr fetch` to acquire its sources";

/// The directory of `at`: a tree under the store, else a directory under the root.
fn location(view: &View, at: &str, root: &Path) -> PathBuf {
    match at.strip_prefix(STORE) {
        Some(tree) => normal(&view.store.join(tree)),
        None => normal(&root.join(at)),
    }
}

/// The directory of `package`: in the store for a tree, else under the root.
fn place(view: &View, package: &Package, root: &Path) -> PathBuf {
    match package.tree {
        true => normal(&view.store.join(&package.dir)),
        false => normal(&root.join(&package.dir)),
    }
}

/// Match a package to its locked source, including equal names and versions from different registries.
fn owns(record: &Record, package: &Package) -> bool {
    if package.name != record.name || package.version.as_deref() != Some(&record.version) {
        return false;
    }
    match &record.source {
        Source::Path(path) => !package.tree && normal(Path::new(path)) == normal(Path::new(&package.dir)),
        Source::Git { .. } => record.revision.as_deref().is_some_and(|rev| {
            package.tree && crate::store::git_tree_of(&package.dir) == Some(crate::store::git_dir(rev).as_str())
        }),
        Source::Registry(_) => record
            .checksum
            .as_deref()
            .and_then(|sum| sum.parse().ok())
            .is_some_and(|sum| {
                package.tree && package.dir == crate::store::source_dir(&record.name, &record.version, &sum)
            }),
    }
}

/// The lookups of the records of a view, which each answer of the view builds once: each record by its domain and its
/// ID, the record that owns each package ([`owns`]), and the package that each record owns. Each lookup gives the first
/// in the order of the view.
struct Lookup<'v> {
    records: FastMap<(&'v str, &'v str), &'v Record>,
    /// By the key of the package in a graph ([`features::key`]).
    owners: FastMap<(bool, &'v str), &'v Record>,
    /// By the domain and the ID of the record.
    packages: FastMap<(&'v str, &'v str), &'v Package>,
}

impl<'v> Lookup<'v> {
    fn of(view: &'v View) -> Self {
        // A record owns only a package of its name and its version.
        let mut named: FastMap<(&str, &str), Vec<&Package>> = FastMap::default();
        for package in &view.packages {
            if let Some(version) = &package.version {
                named.entry((&package.name, version)).or_default().push(package);
            }
        }
        let (mut records, mut owners, mut packages) = (FastMap::default(), FastMap::default(), FastMap::default());
        for record in &view.records {
            let id = (record.domain.as_str(), record.id.as_str());
            records.entry(id).or_insert(record);
            let candidates = named.get(&(record.name.as_str(), record.version.as_str()));
            for package in candidates.into_iter().flatten().filter(|package| owns(record, package)) {
                owners.entry(features::key(package)).or_insert(record);
                packages.entry(id).or_insert(*package);
            }
        }
        Self {
            records,
            owners,
            packages,
        }
    }

    /// The record `id` of the solution of `domain`.
    fn record(&self, domain: &str, id: &str) -> Option<&'v Record> {
        self.records.get(&(domain, id)).copied()
    }

    /// The first record that owns `package`.
    fn owner(&self, package: &Package) -> Option<&'v Record> {
        self.owners.get(&features::key(package)).copied()
    }

    /// The first package that `record` owns.
    fn package(&self, record: &Record) -> Option<&'v Package> {
        self.packages
            .get(&(record.domain.as_str(), record.id.as_str()))
            .copied()
    }
}

/// Metadata `resolve` contains one node per `nodes` entry with dependency edges. Uses `current`, the current package
/// ID, as root. Each node reports the features and edges of this request.
fn resolve(
    w: &mut Writer,
    (view, lookup): (&View, &Lookup<'_>),
    nodes: &[(&Package, String)],
    graph: &features::Graph<'_>,
    current: Option<&str>,
    root: &Path,
) {
    w.object_start();
    w.key("nodes");
    w.array_start();
    for (package, id) in nodes {
        let node = &graph[&features::key(package)];
        // Each edge as `(order of its package, extern name, package ID, kind, condition)`, and each package ID once.
        let mut edges: Vec<(Order, String, String, u8, Option<&str>)> = node
            .edges
            .iter()
            .map(|&(dep, target)| {
                let pkg = self::id(view, lookup, target, root);
                (
                    order(target, &pkg),
                    extern_name(target, dep),
                    pkg,
                    kind(dep),
                    dep.condition(),
                )
            })
            .collect();
        edges.sort();
        edges.dedup();
        let mut dependencies: Vec<&String> = edges.iter().map(|(_, _, pkg, _, _)| pkg).collect();
        dependencies.dedup();
        w.object_start();
        w.key("id");
        w.string(id);
        w.key("dependencies");
        w.array_start();
        dependencies.iter().for_each(|pkg| w.string(pkg));
        w.array_end();
        w.key("deps");
        w.array_start();
        for (at, (_, name, pkg, _, _)) in edges.iter().enumerate() {
            if at > 0 && edges[at - 1].1 == *name && edges[at - 1].2 == *pkg {
                continue;
            }
            w.object_start();
            w.key("name");
            w.string(name);
            w.key("pkg");
            w.string(pkg);
            w.key("dep_kinds");
            w.array_start();
            for (_, _, _, kind, target) in edges.iter().filter(|edge| edge.1 == *name && edge.2 == *pkg) {
                w.object_start();
                w.key("kind");
                kind_value(w, *kind);
                w.key("target");
                super::optional(w, *target);
                w.object_end();
            }
            w.array_end();
            w.object_end();
        }
        w.array_end();
        w.key("features");
        w.array_start();
        for feature in &node.features {
            w.string(feature);
        }
        w.array_end();
        w.object_end();
    }
    w.array_end();
    w.key("root");
    super::optional(w, current);
    w.object_end();
}

/// The kind of `dep` in the order of Cargo: 0 for a normal dependency, 1 for a dev dependency, and 2 for a build
/// dependency.
fn kind(dep: &Dep) -> u8 {
    match dep.class.as_str() {
        "test" => 1,
        "build" => 2,
        _ => 0,
    }
}

fn kind_value(w: &mut Writer, kind: u8) {
    match kind {
        1 => w.string("dev"),
        2 => w.string("build"),
        _ => w.null(),
    }
}

/// The order of Cargo for a package: by name, version, and source.
type Order = (String, Option<Version>, String);

fn order(package: &Package, id: &str) -> Order {
    let version = Version::parse(package.version.as_deref().unwrap_or("0.0.0")).ok();
    (package.name.clone(), version, id.to_owned())
}

/// The package that `dep` of `owner` binds: a member, a path package, the tree of a locked record, or `owner` for a
/// dev-dependency of it on itself.
fn bound<'v>(view: &'v View, lookup: &Lookup<'v>, owner: &'v Package, dep: &Dep) -> Option<&'v Package> {
    match &dep.target {
        Target::Crate if cargo_edge(dep) => Some(owner),
        Target::Member(name) => view.member(name),
        Target::External(..) => match binding(view, lookup, owner, dep)? {
            (_, Bind::Member(name)) => view.member(name),
            (domain, Bind::Record(id)) => lookup.package(lookup.record(domain, id)?),
        },
        Target::Crate => None,
    }
}

/// The lock record that `dep` of `owner` binds.
fn record<'v>(view: &'v View, lookup: &Lookup<'v>, owner: &Package, dep: &Dep) -> Option<&'v Record> {
    match binding(view, lookup, owner, dep)? {
        (domain, Bind::Record(id)) => lookup.record(domain, id),
        (_, Bind::Member(_)) => None,
    }
}

/// What `dep` of `owner` binds in the solution of the domain of `owner`, with that domain: from the `binds` of the
/// member line of a member, else of the first record line whose package `owner` is. The resolver binds each edge
/// ([`crate::resolve::Solved::bind`]), and the view reads the result.
fn binding<'v>(view: &'v View, lookup: &Lookup<'v>, owner: &Package, dep: &Dep) -> Option<(&'v str, &'v Bind)> {
    let (domain, binds) = if owner.member {
        let member = view.members.iter().find(|member| member.name == owner.name)?;
        (&member.domain, &member.binds)
    } else {
        let record = lookup.owner(owner)?;
        (&record.domain, &record.binds)
    };
    // Two equal entries bind one package, so the first of them gives the binding of each.
    let at = owner.deps.iter().position(|held| held == dep)?;
    Some((domain, binds.get(at)?.as_ref()?))
}

/// The code name for dependency `dep` on `target`. Uses its rename or target library name, replacing `-` with `_`.
fn extern_name(target: &Package, dep: &Dep) -> String {
    let package = match &dep.target {
        Target::Member(name) | Target::External(name, ..) => name,
        Target::Crate => &target.name,
    };
    let library = (target.crates.iter()).find(|krate| matches!(krate.kind.as_str(), "lib" | "proc-macro"));
    let name = library
        .filter(|_| dep.name == *package)
        .map_or(&dep.name, |library| &library.name);
    name.replace('-', "_")
}

/// The record of `package`, whose package ID is `id`, in `metadata`, with the fields of Cargo in their order.
fn package_value(w: &mut Writer, (view, lookup): (&View, &Lookup<'_>), (package, id): (&Package, &str), root: &Path) {
    let dir = place(view, package, root);
    w.object_start();
    w.key("name");
    w.string(&package.name);
    w.key("version");
    w.string(package.version.as_deref().unwrap_or("0.0.0"));
    w.key("id");
    w.string(id);
    w.key("license");
    super::optional(w, package.license.as_deref());
    w.key("license_file");
    super::optional(w, package.license_file.as_deref());
    w.key("description");
    super::optional(w, package.description.as_deref());
    w.key("source");
    match package.tree {
        true => w.string(&tree_source(view, lookup, package)),
        false => w.null(),
    }
    // Cargo reads each table of dependencies by name: the normal, the dev, and the build table, then those of each
    // platform, by its condition.
    let mut deps: Vec<&Dep> = package.deps.iter().filter(|dep| cargo_edge(dep)).collect();
    deps.sort_by_key(|dep| (&dep.when, kind(dep), &dep.name));
    w.key("dependencies");
    w.array_start();
    for dep in deps {
        dependency(w, view, (package, &dir), dep, root);
    }
    w.array_end();
    w.key("targets");
    w.array_start();
    for target in targets(package) {
        target_value(w, &target, &dir);
    }
    w.array_end();
    w.key("features");
    w.object_start();
    let mut features: Vec<&(String, Vec<String>)> = package.features.iter().collect();
    features.sort();
    for (name, enables) in features {
        w.key(name);
        w.strings(&enabled(package, enables));
    }
    w.object_end();
    w.key("manifest_path");
    w.display(dir.join("Cargo.toml").display());
    w.key("metadata");
    match &package.metadata {
        Some(metadata) => w.raw(metadata),
        None => w.null(),
    }
    w.key("publish");
    match &package.publish {
        Some(publish) => w.strings(publish),
        None => w.null(),
    }
    w.key("authors");
    w.strings(&[]);
    w.key("categories");
    w.strings(&package.categories);
    w.key("keywords");
    w.strings(&package.keywords);
    for (key, value) in [
        ("readme", &package.readme),
        ("repository", &package.repository),
        ("homepage", &package.homepage),
        ("documentation", &package.documentation),
    ] {
        w.key(key);
        super::optional(w, value.as_deref());
    }
    w.key("edition");
    w.string(&package.edition);
    w.key("links");
    super::optional(w, package.links.as_deref());
    w.key("default_run");
    super::optional(w, package.default_run.as_deref());
    w.key("rust_version");
    super::optional(w, package.rust_version.as_deref());
    w.object_end();
}

/// Whether the edge `dep` has a Cargo form. An edge to a crate of its own package has none, because Cargo links the
/// library of a package into each other target of it. A test edge to that library has one: a dev-dependency of the
/// package on itself, which gives its tests the features of the edge.
pub(super) fn cargo_edge(dep: &Dep) -> bool {
    !matches!(dep.target, Target::Crate) || (dep.class == "test" && dep.artifact.is_none())
}

/// One dependency of `package`, whose directory is `dir`, in `metadata`, as its manifest declares it.
fn dependency(w: &mut Writer, view: &View, (package, dir): (&Package, &Path), dep: &Dep, root: &Path) {
    let (name, version, source, path) = match &dep.target {
        Target::Member(name) => {
            let member = view.member(name);
            let version = member.and_then(|member| member_version(dep, member));
            let path = member.map(|member| normal(&root.join(&member.dir)));
            let version = version
                .and_then(|text| crate::format::semver::VersionReq::parse(text).ok())
                .map(|req| Cow::Owned(req.to_string()));
            (name.as_str(), version, None, path)
        }
        Target::External(name, version, source) => {
            let path = match source {
                Source::Path(path) => Some(normal(&root.join(path))),
                _ => None,
            };
            (name.as_str(), version.as_deref().map(Cow::Borrowed), Some(source), path)
        }
        Target::Crate => (package.name.as_str(), None, None, Some(dir.to_path_buf())),
    };
    w.object_start();
    w.key("name");
    w.string(name);
    w.key("source");
    match source {
        Some(Source::Registry(registry)) => w.string(&self::registry(view, registry)),
        Some(Source::Git { url, reference }) => w.string(&git_source(url, reference, None)),
        _ => w.null(),
    }
    w.key("req");
    w.string(version.as_deref().unwrap_or("*"));
    w.key("kind");
    kind_value(w, kind(dep));
    w.key("rename");
    super::optional(w, (dep.name != name).then_some(dep.name.as_str()));
    w.key("optional");
    w.bool(dep.optional);
    w.key("uses_default_features");
    w.bool(dep.default_features);
    w.key("features");
    w.strings(&dep.features);
    if let Some(files) = &dep.artifact {
        let (kinds, target) = cargo_files(files, &dep.class);
        w.key("artifact");
        w.object_start();
        w.key("kinds");
        w.array_start();
        kinds.iter().for_each(|kind| w.string(kind));
        w.array_end();
        w.key("lib");
        w.bool(files.lib);
        w.key("target");
        super::optional(w, target);
        w.object_end();
    }
    w.key("target");
    super::optional(w, dep.condition());
    // Cargo names the registry of a dependency that its manifest names, as the URL of its index.
    w.key("registry");
    match source {
        Some(Source::Registry(registry)) if &**registry != crate::source::CRATES_IO => {
            w.string(&self::registry(view, registry));
        }
        _ => w.null(),
    }
    // Cargo writes `path` only for a path dependency.
    if let Some(path) = path {
        w.key("path");
        w.display(path.display());
    }
    w.object_end();
}

/// The index of crates.io, as a source of Cargo.
pub(crate) const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

/// Cargo source for registry `identity`. Uses [`CRATES_IO`] for `crates-io`. Otherwise, combines
/// `sparse+`, the index URL, and Cargo's required trailing `/`.
pub(crate) fn source(identity: &str) -> Cow<'static, str> {
    match identity {
        crate::source::CRATES_IO => Cow::Borrowed(CRATES_IO),
        url => Cow::Owned(format!("sparse+{url}/")),
    }
}

/// The kinds and the target of `files` in a Cargo entry of the class `class`. `bin` takes each binary, and Cargo refuses a
/// name beside it. A Cargo package has one library, with no name here. With no target, both tools build for the target of
/// the consumer: the host for a build dependency.
fn cargo_files<'f>(files: &'f Files, class: &str) -> (Vec<&'f str>, Option<&'f str>) {
    let every = files.kinds.iter().any(|kind| kind == "bin");
    let mut kinds: Vec<&str> = (files.kinds.iter())
        .filter(|kind| !(every && kind.starts_with("bin:")))
        .map(|kind| match kind.split_once(':') {
            Some((library, _)) if library != "bin" => library,
            _ => kind,
        })
        .collect();
    kinds.dedup();
    let target = (files.target.as_deref()).filter(|target| match *target {
        "host" => false,
        "target" => class == "build",
        _ => true,
    });
    (kinds, target)
}

/// The key and the value of the git reference `reference` in the Cargo form. None for the default branch, which the
/// native form names `branch = "HEAD"`: Cargo gives it by no key, and reads `branch = "HEAD"` as a branch of that name.
pub(super) fn cargo_ref(reference: &crate::project::GitRef) -> Option<(&'static str, &str)> {
    match super::git_ref(reference) {
        ("branch", "HEAD") => None,
        named => Some(named),
    }
}

/// Cargo git source ID for `url` at `reference`: `git+<url>?<kind>=<value>`. Default branches omit the query. Tree
/// packages append `#<hex>` from `revision`.
pub(crate) fn git_source(url: &str, reference: &crate::project::GitRef, revision: Option<&str>) -> String {
    let query = cargo_ref(reference).map_or_else(String::new, |(kind, value)| format!("?{kind}={value}"));
    let revision = revision.map_or_else(String::new, |revision| {
        format!("#{}", revision.split_once(':').map_or(revision, |(_, hex)| hex))
    });
    format!("git+{url}{query}{revision}")
}

/// Converts the query value between Cargo metadata's Git source and the form encoding of a format 4 lock or package ID.
fn git_query(source: &str, encode: bool) -> Cow<'_, str> {
    let Some((prefix, query)) = source.strip_prefix("git+").and_then(|git| git.split_once('?')) else {
        return Cow::Borrowed(source);
    };
    let Some((kind, tail)) = query.split_once('=') else {
        return Cow::Borrowed(source);
    };
    let (value, suffix) = tail.split_at(tail.rfind('#').unwrap_or(tail.len()));
    if value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
    {
        return Cow::Borrowed(source);
    }
    let value = if encode {
        crate::format::percent_encoded(value, true)
    } else {
        let Some(text) =
            crate::format::percent_decoded(&value.replace('+', " ")).and_then(|bytes| String::from_utf8(bytes).ok())
        else {
            return Cow::Borrowed(source);
        };
        text
    };
    Cow::Owned(format!("git+{prefix}?{kind}={value}{suffix}"))
}

/// The source of Cargo for a package of the registry `name` of `view`.
fn registry(view: &View, name: &str) -> Cow<'static, str> {
    source(crate::project::registry(&view.registries, name))
}

/// The URL of the index of the registry `name` of `view`, as an edge to it names it: `registry-index` of a published
/// `Cargo.toml`, and `registry` of an index line. A sparse index keeps `sparse+`.
fn index_url(view: &View, name: &str) -> String {
    registry(view, name).trim_start_matches("registry+").to_owned()
}

/// The source of Cargo for the package of a tree: the registry of its record.
fn tree_source(view: &View, lookup: &Lookup<'_>, package: &Package) -> Cow<'static, str> {
    match lookup
        .owner(package)
        .map(|record| (&record.source, record.revision.as_deref()))
    {
        Some((Source::Registry(name), _)) => registry(view, name),
        Some((Source::Git { url, reference }, revision)) => Cow::Owned(git_source(url, reference, revision)),
        _ => Cow::Borrowed(CRATES_IO),
    }
}

/// A Cargo target's kinds, crate types, name, root source file, edition, and required features. Includes
/// participation flags for `cargo doc`, doctests, and `cargo test`.
struct Built<'p> {
    kinds: Vec<&'static str>,
    types: Vec<&'static str>,
    name: Cow<'p, str>,
    path: &'p str,
    edition: &'p str,
    requires: &'p [String],
    flags: [bool; 3],
}

/// Cargo target order for `package`. Starts with the library and its same-name crate types, then binaries, examples,
/// tests, benches, and build script. A case of a `ui` crate is no target: Cargo has no such target, and `cargo test`
/// would compile each compile-fail case as a test.
fn targets(package: &Package) -> Vec<Built<'_>> {
    let mut targets: Vec<Built<'_>> = Vec::new();
    for phase in ["lib", "bin", "example", "test", "bench", "custom-build"] {
        for krate in package.crates.iter().filter(|krate| krate.set.is_none()) {
            let Some(crate_kind) = CrateKind::parse(&krate.kind) else {
                continue;
            };
            let ((kind, _), library) = (crate_kind.cargo(), crate_kind.is_library());
            if phase != if library { "lib" } else { kind } {
                continue;
            }
            let flags = match kind {
                _ if library => [krate.doc, krate.doctest, krate.test],
                // cargo-fuzz builds a fuzz crate as a binary that Cargo neither tests nor documents.
                "bin" if crate_kind == CrateKind::Fuzz => [false, false, false],
                "bin" => [krate.doc, false, krate.test],
                "test" | "example" | "bench" => [false, false, krate.test],
                _ => [false, false, false],
            };
            let name = target_name(crate_kind, &krate.name);
            // A library of one name is one target of Cargo, with a crate type for each of its crates. Its lib or
            // proc-macro crate gives its flags, because `sr test` runs the tests and doctests of that crate.
            if library && let Some(library) = targets.iter_mut().find(|target| target.name == name) {
                library.kinds.extend(krate.crate_types.of(crate_kind));
                library.types.extend(krate.crate_types.of(crate_kind));
                if crate_kind.doctests() {
                    library.flags = flags;
                }
                continue;
            }
            targets.push(Built {
                kinds: if library {
                    krate.crate_types.of(crate_kind).collect()
                } else {
                    vec![kind]
                },
                types: krate.crate_types.of(crate_kind).collect(),
                name,
                path: &krate.path,
                edition: &krate.edition,
                requires: &krate.requires,
                flags,
            });
        }
    }
    targets
}

/// One target in `metadata`, whose package is in `dir`.
fn target_value(w: &mut Writer, target: &Built<'_>, dir: &Path) {
    w.object_start();
    w.key("kind");
    w.array_start();
    target.kinds.iter().for_each(|kind| w.string(kind));
    w.array_end();
    w.key("crate_types");
    w.array_start();
    target.types.iter().for_each(|kind| w.string(kind));
    w.array_end();
    w.key("name");
    w.string(&target.name);
    w.key("src_path");
    w.display(normal(&dir.join(target.path)).display());
    w.key("edition");
    w.string(target.edition);
    if !target.requires.is_empty() {
        w.key("required-features");
        w.strings(target.requires);
    }
    for (key, flag) in ["doc", "doctest", "test"].into_iter().zip(target.flags) {
        w.key(key);
        w.bool(flag);
    }
    w.object_end();
}

/// The name of the target of Cargo for the crate `name` of kind `kind`. Cargo names a library as rustc names its crate,
/// with `_` for `-`. Each other crate keeps its name: a build script is `build-script-<stem of its file>`.
pub(crate) fn target_name(kind: CrateKind, name: &str) -> Cow<'_, str> {
    if kind.is_library() {
        Cow::Owned(name.replace('-', "_"))
    } else {
        Cow::Borrowed(name)
    }
}

/// Writes the unit `named` as a `compiler-message` of Cargo names it: `package_id`, `manifest_path`, and `target`, each
/// path absolute. A tree is in `store`, and each other package is under `root`.
pub(crate) fn unit(w: &mut Writer, named: &Named, (root, store): (&Path, &Path)) {
    let base = if named.source.is_some() { store } else { root };
    let dir = normal(&base.join(&named.dir));
    w.key("package_id");
    w.string(&package_id(
        &dir,
        &named.package,
        &named.version,
        named.source.as_deref(),
    ));
    w.key("manifest_path");
    w.display(dir.join("Cargo.toml").display());
    let (kind, _) = named.kind.cargo();
    w.key("target");
    w.object_start();
    w.key("name");
    w.string(&target_name(named.kind, &named.krate));
    w.key("kind");
    w.array_start();
    if named.kind.is_library() {
        named.crate_types.of(named.kind).for_each(|word| w.string(word));
    } else {
        w.string(kind);
    }
    w.array_end();
    w.key("crate_types");
    w.array_start();
    named.crate_types.of(named.kind).for_each(|word| w.string(word));
    w.array_end();
    w.key("src_path");
    w.display(normal(&dir.join(&named.path)).display());
    w.key("edition");
    w.string(named.edition.as_str());
    w.object_end();
}

/// The package ID of Cargo for `package`, whose directory is under `root`.
fn id(view: &View, lookup: &Lookup<'_>, package: &Package, root: &Path) -> String {
    let source = package.tree.then(|| tree_source(view, lookup, package));
    let version = package.version.as_deref().unwrap_or("0.0.0");
    package_id(&root.join(&package.dir), &package.name, version, source.as_deref())
}

/// The package ID of Cargo for the package `name` at `version` in `dir`. A package of the Cargo source `source` has
/// `<source>#<name>@<version>`, with no revision in the source, as Cargo writes it. A path package has
/// `path+file://<dir>#<version>`, with `<name>@` before the version when the last name of the directory differs.
pub(crate) fn package_id(dir: &Path, name: &str, version: &str, source: Option<&str>) -> String {
    if let Some(source) = source {
        let source = git_query(source, true);
        let source = &*source;
        let source = source.rsplit_once('#').map_or(source, |(source, _)| source);
        return format!("{source}#{name}@{version}");
    }
    let dir = normal(dir);
    match dir.file_name().is_some_and(|last| last == name) {
        true => format!("path+{}#{version}", url(&dir)),
        false => format!("path+{}#{name}@{version}", url(&dir)),
    }
}

/// A `file` URL for absolute `path`, as `Url::from_file_path` produces. Encodes URL path-segment-set bytes and
/// non-ASCII bytes as `%XX`.
fn url(path: &Path) -> String {
    let mut url = String::from("file://");
    for component in path.components() {
        let name = match component {
            Component::Prefix(prefix) => prefix.as_os_str(),
            Component::Normal(name) => name,
            Component::RootDir | Component::CurDir | Component::ParentDir => continue,
        };
        url.push('/');
        for &byte in name.as_encoded_bytes() {
            match byte {
                0..=0x20 | 0x7f.. | b'"' | b'#' | b'%' | b'<' | b'>' | b'?' | b'`' | b'{' | b'}' => {
                    write!(url, "%{byte:02X}").unwrap_or_default();
                }
                _ => url.push(char::from(byte)),
            }
        }
    }
    if url == "file://" {
        url.push('/');
    }
    url
}

/// The path of `path` relative to `root`, with `/`, or `None` outside it. Windows keeps the spelling that a process gives
/// its working directory: another case, an 8.3 name, or a junction. So when the paths differ as text, their real paths
/// decide.
fn relative(root: &Path, path: &Path) -> Option<String> {
    let rest = match normal(path).strip_prefix(normal(root)) {
        Ok(rest) => rest.to_path_buf(),
        Err(_) => {
            let real = |path: &Path| crate::sys::fs::real(path).ok();
            real(path)?.strip_prefix(real(root)?).ok()?.to_path_buf()
        }
    };
    Some(crate::sys::fs::slashed(&rest))
}

/// The directory of the current package of the directory `dir` under the root: the deepest member that holds it, or
/// the root.
fn current(view: &View, dir: &str) -> String {
    let holds = |member: &str| {
        member.is_empty()
            || dir
                .strip_prefix(member)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    let deepest = (view.packages.iter())
        .filter(|package| package.member && holds(&package.dir))
        .max_by_key(|package| package.dir.len());
    deepest.map_or_else(String::new, |package| package.dir.clone())
}

/// Each member of a view by its name, the first of each name.
type Members<'v> = FastMap<&'v str, &'v Package>;

fn members(view: &View) -> Members<'_> {
    let mut members = Members::default();
    for package in view.packages.iter().filter(|package| package.member) {
        members.entry(&package.name).or_insert(package);
    }
    members
}

/// Workspace Cargo files served to traced processes, keyed by root-relative path with text. Includes
/// root and member `Cargo.toml` files and `lock`, the root `Cargo.lock` ([`lock`]).
pub(crate) fn served(view: &View, lock: Option<String>) -> Vec<(String, String)> {
    let members = members(view);
    let mut files: Vec<(String, String)> = (view.packages.iter())
        .filter(|package| package.member && !package.dir.is_empty())
        .map(|package| (format!("{}/Cargo.toml", package.dir), member(&members, package)))
        .collect();
    files.push(("Cargo.toml".to_owned(), workspace(view, &members)));
    files.extend(lock.map(|lock| ("Cargo.lock".to_owned(), lock)));
    files
}

/// The name of the Cargo file at `path`, relative to the root, in the directory of the served files. The
/// name is each component, with `%2F` between two components, and `%25` for each `%`. So that directory holds no
/// directory for each member. Reject other paths and names longer than 255 bytes. The tracer uses the same encoding.
pub(crate) fn flat(path: &str) -> Option<String> {
    if !matches!(path, "Cargo.lock" | "Cargo.toml") && !path.ends_with("/Cargo.toml")
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
        || cfg!(windows) && path.contains([':', '\\'])
    {
        return None;
    }
    let name = path.replace('%', "%25").replace('/', "%2F");
    (name.len() <= 255).then_some(name)
}

/// The workspace name of the immutable generated Cargo file at `path`. The native path supplies its stored spelling.
pub(crate) fn logical(path: &Path) -> Option<String> {
    if !std::fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let real = crate::sys::fs::real(path).ok()?;
    let name = real.file_name()?.to_str()?;
    let logical = name.replace("%2F", "/").replace("%25", "%");
    (flat(&logical).as_deref() == Some(name)).then_some(logical)
}

/// The text of the `Cargo.toml` `name` that subrosa serves, from `view`, or `None` when subrosa serves no such file.
pub(crate) fn file(view: &View, name: &str) -> Option<String> {
    let members = members(view);
    match name {
        "Cargo.toml" => Some(workspace(view, &members)),
        _ => {
            let dir = name.strip_suffix("/Cargo.toml")?;
            let package = (view.packages.iter()).find(|package| package.member && package.dir == dir)?;
            Some(member(&members, package))
        }
    }
}

/// The `Cargo.toml` of the root: the package of the root, if any, then `[workspace]` with each other member and its
/// `[workspace.metadata]`. A root with no package, with another member, or with `[workspace.metadata]` has
/// `[workspace]`.
fn workspace(view: &View, members: &Members<'_>) -> String {
    let root = (view.packages.iter()).find(|package| package.member && package.dir.is_empty());
    let mut text = root.map_or_else(String::new, |package| member(members, package));
    if root.is_none() || !view.members_form.is_empty() || view.default_members.is_some() || view.metadata.is_some() {
        text.push_str("[workspace]\n");
        text.push_str(&membership(view));
        text.push_str("resolver = \"3\"\n");
        text.push_str(&workspace_metadata(view));
    }
    text
}

/// The `[workspace.metadata]` of the root `Cargo.toml`, as written in the native root, which the served view and the
/// export share.
fn workspace_metadata(view: &View) -> String {
    (view.metadata.as_deref())
        .and_then(|metadata| toml::tables("workspace.metadata", metadata))
        .unwrap_or_default()
}

/// The `members` and the `exclude` of `[workspace]` of the root `Cargo.toml`, which the served view and the export
/// share. `exclude` comes only with an entry.
fn membership(view: &View) -> String {
    let mut text = format!("members = {}\n", toml::string_array(&view.members_form));
    let has_root = view.packages.iter().any(|p| p.member && p.dir.is_empty());
    let members = || view.packages.iter().filter(|p| p.member);
    if members().any(|p| view.default_member(p) != (!has_root || p.dir.is_empty())) {
        let dirs = members()
            .filter(|p| view.default_member(p))
            .map(|p| if p.dir.is_empty() { "." } else { p.dir.as_str() });
        writeln!(text, "default-members = {}", toml::string_array(dirs)).unwrap_or_default();
    }
    // Cargo adds in-tree path dependencies to a workspace unless the root excludes them.
    let mut paths = BTreeSet::new();
    for dep in members().flat_map(|package| &package.deps) {
        if let Target::External(_, _, Source::Path(path)) = &dep.target
            && matches!(Path::new(path).components().next(), Some(Component::Normal(_)))
            && !view.exclude.iter().any(|dir| Path::new(path).starts_with(dir))
            && !members().any(|member| member.dir == *path)
        {
            paths.insert(path);
        }
    }
    if !view.exclude.is_empty() || !paths.is_empty() {
        let exclude = view.exclude.iter().chain(paths);
        writeln!(text, "exclude = {}", toml::string_array(exclude)).unwrap_or_default();
    }
    text
}

impl View {
    /// Whether a plain command at the workspace root selects this package.
    fn default_member(&self, package: &Package) -> bool {
        package.member
            && self
                .default_members
                .as_ref()
                .is_none_or(|names| names.contains(&package.name))
    }
}

/// The `Cargo.toml` that subrosa serves for the member `package`: each dependency with its source in the workspace.
fn member(members: &Members<'_>, package: &Package) -> String {
    manifest(package, (&[], &[]), |dep| entry(members, package, dep))
}

/// The `Cargo.toml` of `package`: its package data with the lists `include` and `exclude` and its `[package.metadata]`,
/// its crates as explicit targets with no discovery, its features, and each dependency under the table of its class and
/// condition, as the inline table that `entry` gives.
fn manifest(package: &Package, (include, exclude): (&[String], &[String]), entry: impl Fn(&Dep) -> String) -> String {
    let mut text = String::from("[package]\n");
    let mut field = |key: &str, value: Option<&str>| {
        if let Some(value) = value {
            writeln!(text, "{key} = {}", toml::quote(value)).unwrap_or_default();
        }
    };
    field("name", Some(&package.name));
    field("version", package.version.as_deref());
    field("edition", Some(&package.edition));
    field("rust-version", package.rust_version.as_deref());
    field("links", package.links.as_deref());
    field("license", package.license.as_deref());
    field("description", package.description.as_deref());
    field("repository", package.repository.as_deref());
    field("homepage", package.homepage.as_deref());
    field("documentation", package.documentation.as_deref());
    field("readme", package.readme.as_deref());
    field("license-file", package.license_file.as_deref());
    field("default-run", package.default_run.as_deref());
    let build = (package.crates.iter()).find(|krate| krate.kind == "build");
    field("build", build.map(|krate| krate.path.as_str()));
    if build.is_none() {
        text.push_str("build = false\n");
    }
    writeln!(
        text,
        "publish = {}",
        match package.publish.as_deref() {
            Some([]) => "false".to_owned(),
            Some(publish) => toml::string_array(publish),
            None => "true".to_owned(),
        }
    )
    .unwrap_or_default();
    for key in ["autolib", "autobins", "autoexamples", "autotests", "autobenches"] {
        writeln!(text, "{key} = false").unwrap_or_default();
    }
    for (key, items) in [
        ("keywords", &package.keywords[..]),
        ("categories", &package.categories),
        ("include", include),
        ("exclude", exclude),
    ] {
        if !items.is_empty() {
            writeln!(text, "{key} = {}", toml::string_array(items)).unwrap_or_default();
        }
    }
    let metadata = package.metadata.as_deref();
    text.push_str(
        &metadata
            .and_then(|metadata| toml::tables("package.metadata", metadata))
            .unwrap_or_default(),
    );
    for target in targets(package)
        .iter()
        .filter(|target| target.kinds[0] != "custom-build")
    {
        let table = match target.kinds[0] {
            "lib" | "rlib" | "dylib" | "proc-macro" | "cdylib" | "staticlib" => "[lib]",
            "bin" => "[[bin]]",
            "example" => "[[example]]",
            "test" => "[[test]]",
            _ => "[[bench]]",
        };
        writeln!(
            text,
            "\n{table}\nname = {}\npath = {}",
            toml::quote(&target.name),
            toml::quote(target.path)
        )
        .unwrap_or_default();
        if target.edition != package.edition {
            writeln!(text, "edition = {}", toml::quote(target.edition)).unwrap_or_default();
        }
        if target.kinds == ["proc-macro"] {
            text.push_str("proc-macro = true\n");
        } else if table == "[lib]" || (table == "[[example]]" && target.types != ["bin"]) {
            writeln!(text, "crate-type = {}", toml::string_array(&target.types)).unwrap_or_default();
        }
        if !target.requires.is_empty() {
            writeln!(text, "required-features = {}", toml::string_array(target.requires)).unwrap_or_default();
        }
        let harness = (package.crates.iter()).find(|krate| krate.name == *target.name && krate.path == target.path);
        // A crate that `sr test` does not test is one that `cargo test` does not test, and so for
        // `sr doc` and `cargo doc`.
        let [doc, doctest, test] = target.flags;
        if test != matches!(table, "[lib]" | "[[bin]]" | "[[test]]") {
            writeln!(text, "test = {test}").unwrap_or_default();
        }
        if table == "[lib]" && !doctest {
            text.push_str("doctest = false\n");
        }
        if matches!(table, "[lib]" | "[[bin]]") && !doc {
            text.push_str("doc = false\n");
        }
        // `sr bench` runs each bench crate alone, so `cargo bench` runs no library and no binary.
        if matches!(table, "[lib]" | "[[bin]]") {
            text.push_str("bench = false\n");
        }
        if matches!(table, "[[test]]" | "[[bench]]") && harness.is_some_and(|krate| !krate.harness) {
            text.push_str("harness = false\n");
        }
    }
    if !package.features.is_empty() {
        text.push_str("\n[features]\n");
        for (name, enables) in &package.features {
            writeln!(
                text,
                "{} = {}",
                toml::key(name),
                toml::string_array(enabled(package, enables))
            )
            .unwrap_or_default();
        }
    }
    let mut deps: Vec<&Dep> = package.deps.iter().filter(|dep| cargo_edge(dep)).collect();
    deps.sort_by_key(|dep| (&dep.when, kind(dep), &dep.name));
    let mut table = None;
    for dep in deps {
        let name = ["dependencies", "dev-dependencies", "build-dependencies"][usize::from(kind(dep))];
        let header = match dep.target_key() {
            Some(when) => format!("[target.{}.{name}]", toml::key(when)),
            None => format!("[{name}]"),
        };
        if table.as_ref() != Some(&header) {
            writeln!(text, "\n{header}").unwrap_or_default();
            table = Some(header);
        }
        writeln!(text, "{} = {}", toml::key(&dep.name), entry(dep)).unwrap_or_default();
    }
    text
}

/// The files that a member publishes: its `Cargo.toml`, and its `Cargo.lock` when it has a binary.
#[derive(Debug)]
pub(crate) struct Published {
    pub(crate) manifest: String,
    pub(crate) lock: Option<String>,
}

/// The published form of the member `name` of `view` for the registry `registry`.
/// `lock` holds the lock of its domain. The form holds each crate whose root file `contains` selects.
/// It leaves out each edge of [`refused`]. `readme` and `license` name their files in the archive. `checksums` gives the
/// name, the version, and the checksum of each member that it depends on, for its `Cargo.lock`. `profile` gives the
/// profile of a program from the names of the packages of its `Cargo.lock` ([`export::program_profile`]).
///
/// # Errors
///
/// The error of `profile`.
pub(crate) fn published(
    view: &View,
    lock: &Lock,
    (name, registry): (&str, &str),
    (contains, readme, license): (impl Fn(&str) -> bool, Option<&str>, Option<&str>),
    (checksums, profile): (&[(String, String, String)], impl Fn(&[&str]) -> io::Result<String>),
) -> Result<Published, Vec<Diagnostic>> {
    let Some(package) = view.member(name) else {
        return Err(vec![Diagnostic::error(
            "SR4003",
            format!("no member is named `{name}`"),
        )]);
    };
    let lookup = Lookup::of(view);
    let mut kept = package.clone();
    (kept.readme, kept.license_file) = (readme.map(str::to_owned), license.map(str::to_owned));
    kept.crates.retain(|krate| contains(&krate.path));
    let parts = |dep: &Dep| publishing((view, &lookup), lock, (package, registry), dep);
    kept.deps.retain(|dep| parts(dep).is_some());
    let mut manifest = manifest(&kept, (&[], &[]), |dep| {
        table(parts(dep).unwrap_or_default(), dep, &package.name)
    });
    // Cargo before 1.78 reads no `Cargo.lock` of format 4.
    let old = (kept.rust_version.as_deref().and_then(crate::resolve::release))
        .is_some_and(|bound| bound < Version::new(1, 78, 0));
    let mut lock = None;
    if kept.crates.iter().any(|krate| krate.kind == "bin") {
        let packages = shipped((view, &lookup), &kept, registry, checksums);
        // `cargo install` reads the profile in the manifest of the program.
        let names: Vec<&str> = packages.iter().map(|package| package.name).collect();
        manifest.push_str(&profile(&names).map_err(crate::engine::resource)?);
        lock = Some(text(&packages, if old { 3 } else { 4 }, crate::NAME));
    }
    Ok(Published { manifest, lock })
}

/// The line of the index of `registry` for the published form of the member `name` of `view`,
/// as the registry writes it from the metadata of a publish: the edges of the published `Cargo.toml`, its
/// features, with `features2` and `v` 2 for a feature with `dep:` or `?`, and the checksum `checksum` of its archive.
/// It holds no `pubtime`. `lock` is that of [`published`].
pub(crate) fn line(view: &View, lock: &Lock, (name, registry): (&str, &str), checksum: &str) -> String {
    let Some(package) = view.member(name) else {
        return String::new();
    };
    let mut w = Writer::new();
    w.object_start();
    w.key("name");
    w.string(name);
    w.key("vers");
    w.string(package.version.as_deref().unwrap_or("0.0.0"));
    w.key("deps");
    w.array_start();
    for edge in edges((view, &Lookup::of(view)), lock, (package, registry)) {
        w.object_start();
        w.key("name");
        w.string(&edge.dep.name);
        w.key("req");
        w.string(&edge.requirement);
        edge.write_fields(&mut w);
        w.key("package");
        super::optional(&mut w, (edge.dep.name != edge.package).then_some(edge.package));
        w.object_end();
    }
    w.array_end();
    w.key("cksum");
    w.string(checksum);
    let features: Vec<_> = package
        .features
        .iter()
        .map(|(name, enables)| {
            let entries = enabled(package, enables);
            let second = entries
                .iter()
                .any(|entry| entry.starts_with("dep:") || entry.contains("?/"));
            (name, entries, second)
        })
        .collect();
    let v2 = features.iter().any(|(_, _, second)| *second);
    for (key, second) in [("features", false), ("features2", true)] {
        if second && !v2 {
            continue;
        }
        w.key(key);
        w.object_start();
        for (name, entries, _) in features.iter().filter(|(_, _, group)| *group == second) {
            w.key(name);
            w.strings(entries);
        }
        w.object_end();
    }
    w.key("yanked");
    w.bool(false);
    w.key("links");
    super::optional(&mut w, package.links.as_deref());
    w.key("rust_version");
    super::optional(&mut w, package.rust_version.as_deref());
    if v2 {
        w.key("v");
        w.u64(2);
    }
    w.object_end();
    w.finish()
}

/// The metadata of a publish of the member `name` of `view` to `registry`: the JSON of the
/// web API of Cargo, with the edges of the published form. `readme` gives the path of the readme in the archive and its
/// text, and `license` the path of the license file. `lock` is that of [`published`].
pub(crate) fn publish_metadata(
    view: &View,
    lock: &Lock,
    (name, registry): (&str, &str),
    (readme, license): (Option<(&str, &str)>, Option<&str>),
) -> String {
    let Some(package) = view.member(name) else {
        return String::new();
    };
    let mut w = Writer::new();
    w.object_start();
    w.key("name");
    w.string(name);
    w.key("vers");
    w.string(package.version.as_deref().unwrap_or("0.0.0"));
    w.key("deps");
    w.array_start();
    for edge in edges((view, &Lookup::of(view)), lock, (package, registry)) {
        w.object_start();
        w.key("name");
        w.string(edge.package);
        w.key("version_req");
        w.string(&edge.requirement);
        edge.write_fields(&mut w);
        w.key("explicit_name_in_toml");
        super::optional(
            &mut w,
            (edge.dep.name != edge.package).then_some(edge.dep.name.as_str()),
        );
        w.object_end();
    }
    w.array_end();
    w.key("features");
    w.object_start();
    for (feature, enables) in &package.features {
        w.key(feature);
        w.strings(&enabled(package, enables));
    }
    w.object_end();
    w.key("authors");
    w.strings(&[]);
    for (key, value) in [
        ("description", package.description.as_deref()),
        ("documentation", package.documentation.as_deref()),
        ("homepage", package.homepage.as_deref()),
        ("readme", readme.map(|(_, text)| text)),
        ("readme_file", readme.map(|(path, _)| path)),
    ] {
        w.key(key);
        super::optional(&mut w, value);
    }
    w.key("keywords");
    w.strings(&package.keywords);
    w.key("categories");
    w.strings(&package.categories);
    for (key, value) in [
        ("license", package.license.as_deref()),
        ("license_file", license),
        ("repository", package.repository.as_deref()),
    ] {
        w.key(key);
        super::optional(&mut w, value);
    }
    w.key("badges");
    w.object_start();
    w.object_end();
    w.key("links");
    super::optional(&mut w, package.links.as_deref());
    w.key("rust_version");
    super::optional(&mut w, package.rust_version.as_deref());
    w.object_end();
    w.finish()
}

/// One edge of the published form of a member, as a registry names it in its index and in its API.
struct Edge<'v> {
    dep: &'v Dep,
    /// The name of its package.
    package: &'v str,
    /// Its requirement in the published form.
    requirement: String,
    /// `normal`, `dev`, or `build`.
    kind: &'static str,
    /// The URL of the index of its registry, or `None` for the registry of the member.
    registry: Option<String>,
}

impl Edge<'_> {
    /// The fields that the registry index and upload metadata share.
    fn write_fields(&self, w: &mut Writer) {
        w.key("features");
        w.strings(&self.dep.features);
        w.key("optional");
        w.bool(self.dep.optional);
        w.key("default_features");
        w.bool(self.dep.default_features);
        w.key("target");
        super::optional(w, self.dep.condition());
        w.key("kind");
        w.string(self.kind);
        w.key("registry");
        super::optional(w, self.registry.as_deref());
    }
}

/// The edges of the published form of `package` of `view` for `registry`, by kind, name, and condition. `lock` is that of
/// [`published`].
fn edges<'v>(
    (view, lookup): (&View, &Lookup<'_>),
    lock: &Lock,
    (package, registry): (&'v Package, &str),
) -> Vec<Edge<'v>> {
    let mut deps: Vec<&Dep> = package
        .deps
        .iter()
        .filter(|dep| !matches!(dep.target, Target::Crate))
        .collect();
    deps.sort_by_key(|dep| (kind(dep), &dep.name, &dep.when));
    let mut edges = Vec::with_capacity(deps.len());
    for dep in deps {
        let Some(parts) = publishing((view, lookup), lock, (package, registry), dep) else {
            continue;
        };
        let (Target::Member(named) | Target::External(named, ..)) = &dep.target else {
            continue;
        };
        let requirement = (parts.iter())
            .find_map(|part| part.strip_prefix("version = "))
            .map_or_else(|| "*".to_owned(), |quoted| quoted.trim_matches('"').to_owned());
        let source = match &dep.target {
            Target::External(_, _, Source::Registry(source)) => &**source,
            _ => registry,
        };
        edges.push(Edge {
            dep,
            package: named,
            requirement,
            kind: ["normal", "dev", "build"][usize::from(kind(dep))],
            // An edge to another registry names the URL of its index. An edge with none is of the same registry.
            registry: (source != registry).then(|| index_url(view, source)),
        });
    }
    edges
}

/// A requirement that the published form of a package raises to the version that its lock tested.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Raised {
    /// The registry of the edge.
    pub registry: String,
    /// The package of the edge.
    pub package: String,
    /// The requirement in the manifest.
    pub written: String,
    /// The requirement in the published form.
    pub tested: String,
}

/// Each requirement of the member `name` of `view` that its published form for `registry` raises. `lock` is that of
/// [`published`].
pub(crate) fn raised(view: &View, lock: &Lock, (name, registry): (&str, &str)) -> Vec<Raised> {
    let Some(package) = view.member(name) else {
        return Vec::new();
    };
    let lookup = Lookup::of(view);
    // With no lock, each edge keeps the requirement of its manifest.
    let empty = Lock::default();
    let [written, tested] = [&empty, lock].map(|lock| edges((view, &lookup), lock, (package, registry)));
    (written.into_iter().zip(tested))
        .filter(|(written, tested)| written.requirement != tested.requirement)
        .filter_map(|(written, tested)| match &written.dep.target {
            Target::External(_, _, Source::Registry(source)) => Some(Raised {
                registry: source.to_string(),
                package: written.package.to_owned(),
                written: written.requirement,
                tested: tested.requirement,
            }),
            _ => None,
        })
        .collect()
}

/// The members that the published form of the member `name` of `view` for `registry` names: through each edge of a
/// normal or a build table to a member that publishes there, and each test edge that the form keeps (`publishing`).
/// Each one publishes before `name`.
pub(crate) fn needs(view: &View, name: &str, registry: &str) -> Vec<String> {
    let Some(package) = view.member(name) else {
        return Vec::new();
    };
    // The edge of a member reads no lock.
    let (lock, lookup) = (Lock::default(), Lookup::of(view));
    let mut needs: Vec<String> = Vec::new();
    for dep in &package.deps {
        if let Target::Member(other) = &dep.target
            && publishing((view, &lookup), &lock, (package, registry), dep).is_some()
            && !needs.contains(other)
        {
            needs.push(other.clone());
        }
    }
    needs
}

/// The members of the published `Cargo.lock` of the member `name` of `view` for `registry`: each member
/// that its published form names ([`needs`]), and each member that publishes there and that those reach through edges
/// of a normal or a build table, to the closure.
pub(crate) fn lock_members(view: &View, name: &str, registry: &str) -> Vec<String> {
    let publishes = |name: &str| view.member(name).is_some_and(|other| other.publishes(registry));
    // The package needs the members of its published form. Each of them needs only its normal and build edges.
    let mut members = needs(view, name, registry);
    let mut at = 0;
    while at < members.len() {
        let deps = view
            .member(&members[at])
            .map(|package| &package.deps[..])
            .unwrap_or_default();
        for dep in deps.iter().filter(|dep| dep.class != "test") {
            if let Target::Member(member) = &dep.target
                && publishes(member)
                && *member != name
                && !members.contains(member)
            {
                members.push(member.clone());
            }
        }
        at += 1;
    }
    members.sort();
    members
}

/// A warning for each edge of the member `name` of `view` that the published form for `registry` leaves out though a build
/// can need it. SR4011 for each edge of [`refused`], which only the list of an archive leaves out, and for a test edge
/// that needs built files. SR4014 for a test edge to a member that publishes there and needs `name` through edges of a
/// normal or a build table.
pub(crate) fn omitted(view: &View, name: &str, registry: &str) -> Vec<Diagnostic> {
    let mut warnings = refused(view, (name, registry), ("", ""));
    for warning in &mut warnings {
        warning.severity = Severity::Warning;
    }
    let deps = view.member(name).map_or(&[][..], |package| &package.deps);
    warnings.extend(deps.iter().filter(|dep| dep.class == "test").filter_map(|dep| {
        let (code, why) = match &dep.target {
            _ if dep.artifact.is_some() => ("SR4011", "a registry holds no edge to built files".to_owned()),
            Target::Member(other)
                if view.member(other).is_some_and(|other| other.publishes(registry)) && reaches(view, other, name) =>
            {
                let why = "through its dependencies, so neither could publish before the other";
                ("SR4014", format!("`{other}` needs `{name}` {why}"))
            }
            _ => return None,
        };
        let message = format!("`{name}` publishes with no test dependency `{}`", dep.name);
        Some(
            (Diagnostic::warning(code, message).note(why))
                .note("the tests of the published package do not build where they need it"),
        )
    }));
    warnings
}

/// SR4011 for each edge of a normal or a build table of the member `name` of `view` that `registry` cannot hold: a path
/// or a git edge, an edge to a member that does not publish there, or the need of built files. `native` is the file name
/// and the text of its native manifest, which each error names.
pub(crate) fn refused(view: &View, (name, registry): (&str, &str), native: (&str, &str)) -> Vec<Diagnostic> {
    let publishes = |member: &str| view.member(member).is_some_and(|member| member.publishes(registry));
    let deps = view.member(name).map_or(&[][..], |package| &package.deps);
    (deps.iter().filter(|dep| dep.class != "test"))
        .filter_map(|dep| {
            let why = match &dep.target {
                _ if dep.artifact.is_some() => "it needs built files of its package".to_owned(),
                Target::Member(member) if !publishes(member) => {
                    format!("the member `{member}` does not publish to `{registry}`")
                }
                Target::External(_, _, Source::Path(_)) => "it is a path dependency".to_owned(),
                Target::External(_, _, Source::Git { .. }) => "it is a git dependency".to_owned(),
                _ => return None,
            };
            let message = format!("`{name}` cannot publish its dependency `{}`: {why}", dep.name);
            let mut error =
                Diagnostic::error("SR4011", message).help("a registry holds edges to versions of registries alone");
            if dep.artifact.is_some() {
                error = error.help(format!(
                    "add the built files to `{name}`, and read them from the directory of `{name}`"
                ));
            }
            Some(placed(error, native, dep))
        })
        .collect()
}

/// Whether the published form of `package` for `registry` keeps its test edge to the member `name` (owner, 2026-10-29):
/// `name` publishes to `registry`, and it does not need `package` through edges of a normal or a build table, which
/// would make a cycle of publishes.
fn kept(view: &View, (package, registry): (&Package, &str), name: &str) -> bool {
    view.member(name).is_some_and(|other| other.publishes(registry)) && !reaches(view, name, &package.name)
}

/// Whether the member `from` of `view` reaches the member `to` through edges of a normal or a build table.
fn reaches(view: &View, from: &str, to: &str) -> bool {
    let (mut pending, mut seen) = (vec![from], Vec::new());
    while let Some(name) = pending.pop() {
        if name == to {
            return true;
        }
        if seen.contains(&name) {
            continue;
        }
        seen.push(name);
        for dep in view.member(name).iter().flat_map(|package| &package.deps) {
            if let (Target::Member(next), false) = (&dep.target, dep.class == "test") {
                pending.push(next);
            }
        }
    }
    false
}

/// The keys of the source of the edge `dep` of `package` in its published form for `registry`, or `None` for an edge
/// that the form leaves out: an edge that no registry holds ([`refused`]), and a test edge to a member that does not
/// publish to `registry` or that needs `package` (owner, 2026-10-29). A consumer builds no test edge, and the tests of
/// the published package build with each test edge that it keeps. A registry edge of a normal or a build
/// table takes its requirement raised to its lowest version in the solutions of `lock`, an edge to a member takes the
/// version of the member, and an edge to a registry other than crates.io names the index of its registry.
fn publishing(
    (view, lookup): (&View, &Lookup<'_>),
    lock: &Lock,
    (package, registry): (&Package, &str),
    dep: &Dep,
) -> Option<Vec<String>> {
    let test = dep.class == "test";
    let (version, source) = match &dep.target {
        _ if dep.artifact.is_some() => return None,
        Target::Member(member) if test && !kept(view, (package, registry), member) => return None,
        Target::Member(member) => {
            let other = view.member(member).filter(|other| other.publishes(registry))?;
            (other.version.as_deref().unwrap_or("0.0.0").to_owned(), registry)
        }
        Target::External(_, requirement, Source::Registry(source)) => {
            let written = requirement.as_deref().unwrap_or("*");
            let lowest = (!test)
                .then(|| record(view, lookup, package, dep))
                .flatten()
                .and_then(|record| crate::resolve::lowest(lock, &record.id, package.rust_version.as_deref()));
            let version = lowest.map_or_else(|| written.to_owned(), |lowest| VersionReq::raise(written, lowest));
            (version, &**source)
        }
        Target::Crate | Target::External(..) => return None,
    };
    let index = (source != crate::source::CRATES_IO)
        .then(|| format!("registry-index = {}", toml::quote(&index_url(view, source))));
    Some(
        [format!("version = {}", toml::quote(&version))]
            .into_iter()
            .chain(index)
            .collect(),
    )
}

/// The packages of the published `Cargo.lock` of `package`: the package, each record that the `default`
/// solution binds to one of its edges, and each record that those reach. An edge of a normal or a build table to a
/// member is a record of `registry`, with the checksum that `checksums` gives it, and with its own edges of a
/// normal or a build table. So is a test edge of `package` to a member that the published form keeps.
fn shipped<'v>(
    (view, lookup): (&'v View, &Lookup<'v>),
    package: &'v Package,
    registry: &str,
    checksums: &'v [(String, String, String)],
) -> Vec<Locked<'v>> {
    let mut packages = vec![Locked {
        name: &package.name,
        version: package.version.as_deref().unwrap_or("0.0.0"),
        source: None,
        checksum: None,
        deps: Vec::new(),
    }];
    let (mut members, mut records): (FastMap<&str, usize>, FastMap<&str, usize>) =
        (FastMap::default(), FastMap::default());
    members.insert(&package.name, 0);
    let mut pending: Vec<(usize, &Package)> = vec![(0, package)];
    let mut walked: Vec<(usize, &Record)> = Vec::new();
    while let Some((at, member)) = pending.pop() {
        let mut deps = Vec::new();
        for dep in member.deps.iter().filter(|dep| at == 0 || dep.class != "test") {
            match &dep.target {
                Target::Member(name) => {
                    let Some(other) = view.member(name) else {
                        continue;
                    };
                    let index = match members.get(name.as_str()) {
                        Some(&index) => index,
                        None => {
                            let version = other.version.as_deref().unwrap_or("0.0.0");
                            let checksum = (checksums.iter())
                                .find(|(known, at, _)| known == name && at == version)
                                .map(|(.., checksum)| checksum.as_str());
                            packages.push(Locked {
                                name,
                                version,
                                source: Some(self::registry(view, registry)),
                                checksum,
                                deps: Vec::new(),
                            });
                            members.insert(name, packages.len() - 1);
                            pending.push((packages.len() - 1, other));
                            packages.len() - 1
                        }
                    };
                    deps.push(index);
                }
                Target::External(_, _, Source::Registry(_)) => {
                    if let Some(record) = record(view, lookup, member, dep) {
                        deps.push(locked_record(view, record, (&mut packages, &mut records), &mut walked));
                    }
                }
                _ => {}
            }
        }
        packages[at].deps = deps;
        while let Some((index, record)) = walked.pop() {
            let mut reached = Vec::new();
            for id in &record.deps {
                if let Some(next) = lookup.record(&record.domain, id) {
                    reached.push(locked_record(view, next, (&mut packages, &mut records), &mut walked));
                }
            }
            packages[index].deps = reached;
        }
    }
    packages
}

/// The index of `record` in `packages`, added once, with its place in `records`. A new record joins `walked`, whose
/// edges are not in `packages` yet.
fn locked_record<'v>(
    view: &View,
    record: &'v Record,
    (packages, records): (&mut Vec<Locked<'v>>, &mut FastMap<&'v str, usize>),
    walked: &mut Vec<(usize, &'v Record)>,
) -> usize {
    if let Some(&index) = records.get(record.id.as_str()) {
        return index;
    }
    packages.push(Locked {
        name: &record.name,
        version: &record.version,
        source: match &record.source {
            Source::Registry(name) => Some(registry(view, name)),
            Source::Git { url, reference } => Some(Cow::Owned(git_source(url, reference, record.revision.as_deref()))),
            Source::Path(_) => None,
        },
        checksum: (record.checksum.as_deref()).map(|checksum| checksum.trim_start_matches("sha256:")),
        deps: Vec::new(),
    });
    records.insert(&record.id, packages.len() - 1);
    walked.push((packages.len() - 1, record));
    packages.len() - 1
}

/// The Cargo requirement on a member path. An explicit wildcard exports a path without a version.
/// Otherwise, an imported edge keeps its requirement. A native edge defaults to the member version outside test tables.
fn member_version<'p>(dep: &'p Dep, member: &'p Package) -> Option<&'p str> {
    match dep.member_version.as_deref() {
        Some("*") => None,
        Some(req) => Some(req),
        None => (dep.class != "test").then(|| member.version.as_deref().unwrap_or("0.0.0")),
    }
}

/// The `Cargo.toml` inline table for `package`'s `dep`. Holds source with package-relative paths, rename, features,
/// and flags.
fn entry(members: &Members<'_>, package: &Package, dep: &Dep) -> String {
    let mut parts = Vec::new();
    match &dep.target {
        Target::Member(name) => {
            let member = members.get(name.as_str());
            if let Some(version) = member.and_then(|member| member_version(dep, member)) {
                parts.push(format!("version = {}", toml::quote(version)));
            }
            let dir = member.map_or_else(|| PathBuf::from(name), |member| PathBuf::from(&member.dir));
            parts.push(format!("path = {}", toml::quote(&between(&package.dir, &dir))));
        }
        Target::Crate => parts.push("path = \".\"".to_owned()),
        Target::External(_, version, source) => {
            if let Some(version) = version {
                parts.push(format!("version = {}", toml::quote(version)));
            }
            match source {
                Source::Path(path) => {
                    parts.push(format!(
                        "path = {}",
                        toml::quote(&between(&package.dir, &normal(Path::new(path))))
                    ));
                }
                Source::Registry(registry) if &**registry != "crates-io" => {
                    parts.push(format!("registry = {}", toml::quote(registry)));
                }
                Source::Registry(_) => {}
                Source::Git { url, reference } => {
                    parts.push(format!("git = {}", toml::quote(url)));
                    if let Some((kind, value)) = cargo_ref(reference) {
                        parts.push(format!("{kind} = {}", toml::quote(value)));
                    }
                }
            }
        }
    }
    table(parts, dep, &package.name)
}

/// The `Cargo.toml` inline table of the edge `dep` of the package `owner` with the keys `parts` of its source, then its
/// rename, features, and flags.
fn table(mut parts: Vec<String>, dep: &Dep, owner: &str) -> String {
    let named = match &dep.target {
        Target::Member(named) | Target::External(named, ..) => named,
        Target::Crate => owner,
    };
    if dep.name != *named {
        parts.push(format!("package = {}", toml::quote(named)));
    }
    if !dep.features.is_empty() {
        parts.push(format!("features = {}", toml::string_array(&dep.features)));
    }
    if !dep.default_features {
        parts.push("default-features = false".to_owned());
    }
    if dep.optional {
        parts.push("optional = true".to_owned());
    }
    if let Some(files) = &dep.artifact {
        let (kinds, target) = cargo_files(files, &dep.class);
        parts.push(format!("artifact = {}", toml::string_array(&kinds)));
        parts.extend(target.map(|target| format!("target = {}", toml::quote(target))));
        if files.lib {
            parts.push("lib = true".to_owned());
        }
    }
    format!("{{ {} }}", parts.join(", "))
}

/// `diagnostic` at the entry of `dep` in `text`, the native manifest `file` of its package.
fn placed(diagnostic: Diagnostic, (file, text): (&str, &str), dep: &Dep) -> Diagnostic {
    let table = match dep.class.as_str() {
        "test" => DepClass::Test,
        "build" => DepClass::Build,
        _ => DepClass::Normal,
    };
    let table = match &dep.scope {
        Some(krate) => format!("crates.{krate}.{}", table.table()),
        None => table.table().to_owned(),
    };
    match crate::resolve::span(text.as_bytes(), &format!("{table}.{}", dep.name)) {
        Some(span) => diagnostic.with_source(file, text).label(span, "declared here"),
        None => diagnostic,
    }
}

/// For an optional dependency, Cargo writes `x/f` where native writes `dep:x/f`, and `x?/f` where native writes `x/f`.
fn enabled(package: &Package, enables: &[String]) -> Vec<String> {
    let optional = |name: &str| (package.deps.iter()).any(|dep| dep.optional && dep.name == name);
    (enables.iter())
        .map(|item| match crate::project::Entry::parse(item) {
            crate::project::Entry::Dep(forward) if forward.contains('/') => forward.to_owned(),
            crate::project::Entry::Weak(dep, feature) if optional(dep) => format!("{dep}?/{feature}"),
            _ => item.clone(),
        })
        .collect()
}

/// One package of `Cargo.lock`: its name, version, source, checksum, and the index of each package that it depends on.
struct Locked<'v> {
    name: &'v str,
    version: &'v str,
    source: Option<Cow<'v, str>>,
    checksum: Option<&'v str>,
    deps: Vec<usize>,
}

/// One package of the `Cargo.lock` that a project holds. The export reads it for the packages that only the lock rule
/// of Cargo needs ([`keep`]).
#[derive(Debug)]
pub(crate) struct Held {
    name: String,
    version: String,
    bucket: Bucket,
    source: Option<String>,
    checksum: Option<String>,
    /// The index of each package that it depends on.
    deps: Vec<usize>,
}

impl Held {
    /// The package in the form of the export, with the dependencies `deps`.
    fn locked(&self, deps: Vec<usize>) -> Locked<'_> {
        Locked {
            name: &self.name,
            version: &self.version,
            source: self.source.as_deref().map(Cow::Borrowed),
            checksum: self.checksum.as_deref(),
            deps,
        }
    }
}

/// The root `Cargo.lock` that a project holds: its text, and each of its packages.
#[derive(Debug, Default)]
pub(crate) struct HeldLock {
    /// The text, as the file holds it.
    text: String,
    /// Each package. A file that does not read holds none.
    pub(crate) packages: Vec<Held>,
    /// Whether each dependency of the file names one of its packages.
    whole: bool,
    /// The URL, the full revision, and the short `rev` of each git source whose `rev` the file writes short.
    pub(crate) short: Vec<(String, String, String)>,
}

impl HeldLock {
    /// The short `rev` that the file writes for the git source of `url` at the full revision `rev`.
    pub(crate) fn short_rev(&self, url: &str, rev: &str) -> Option<&str> {
        (self.short.iter())
            .find(|(held, full, _)| held == url && full == rev)
            .map(|(.., short)| short.as_str())
    }
}

/// The `Cargo.lock` `bytes` that a project holds. A file that does not read holds no package, so the export then holds
/// the records of the native locks alone.
pub(crate) fn held(bytes: &[u8]) -> HeldLock {
    let (format, locked) = crate::format::lock::cargo::read_format(bytes).unwrap_or_default();
    let short = (locked.iter())
        .filter_map(|package| {
            let git = package.git()?;
            match git.reference? {
                (kind, rev) if kind == "rev" && rev != git.revision && git.revision.starts_with(&rev) => {
                    Some((git.url, git.revision, rev))
                }
                _ => None,
            }
        })
        .collect();
    let edges = crate::format::lock::cargo::edges(&locked);
    let whole = (locked.iter().zip(&edges)).all(|(package, deps)| package.dependencies.len() == deps.len());
    let packages = (locked.into_iter().zip(edges))
        .map(|(mut package, deps)| {
            if format >= 4
                && let Some(source) = &mut package.source
                && let Cow::Owned(raw) = git_query(source, false)
            {
                *source = raw;
            }
            Held {
                bucket: package.version.compat_bucket(),
                version: package.version.to_string(),
                name: package.name,
                source: package.source,
                checksum: package.checksum.map(|checksum| checksum.hex().digits(64).to_owned()),
                deps,
            }
        })
        .collect();
    HeldLock {
        text: String::from_utf8(bytes.to_vec()).unwrap_or_default(),
        packages,
        whole,
        short,
    }
}

/// The text of the root `Cargo.lock` that a process of a build reads: the packages of `view`, and each one that only the
/// lock rule of Cargo needs, as the `Cargo.lock` `held` of the project binds it. A nested Cargo compares its own text
/// with this one, and writes a text that differs into the checkout.
pub(crate) fn lock(view: &View, held: &HeldLock) -> String {
    lock_text(&locked(view, &held.packages), held, 4)
}

/// The packages of the root `Cargo.lock`: each member, then each record of each `default` solution once, by its
/// identity. A record names a member in its edges by the name of the member, as the resolve of the export gives it
/// (`resolve::CargoLock`). Then each package that the `Cargo.lock` `held` of the project binds beyond them ([`keep`]).
fn locked<'v>(view: &'v View, held: &'v [Held]) -> Vec<Locked<'v>> {
    let members: Vec<&Package> = view.packages.iter().filter(|package| package.member).collect();
    // The index of each package of the lock: each member by its name, then each record once, by its identity.
    let mut places: FastMap<&str, usize> = FastMap::default();
    for (at, package) in members.iter().enumerate() {
        places.entry(&package.name).or_insert(at);
    }
    let mut records: Vec<&Record> = Vec::new();
    let mut ids: FastMap<&str, usize> = FastMap::default();
    for record in &view.records {
        if let Entry::Vacant(id) = ids.entry(&record.id) {
            id.insert(members.len() + records.len());
            records.push(record);
        }
    }
    // The lock of the export of `sr export` names a member in the edges of a record by its name, which no identity of
    // a record is (`resolve::CargoLock`).
    let index = |id: &String| ids.get(id.as_str()).or_else(|| places.get(id.as_str())).copied();
    let lookup = Lookup::of(view);
    // The index of each record that the lock binds to a member, by the name of the member.
    let mut bound: FastMap<&str, Vec<usize>> = FastMap::default();
    for member in &view.members {
        (bound.entry(&member.name).or_default()).extend(member.deps.iter().filter_map(index));
    }
    let mut packages: Vec<Locked<'_>> = (members.iter())
        .map(|package| {
            let bound = bound.get(package.name.as_str()).into_iter().flatten().copied();
            let named = (package.deps.iter()).filter_map(|dep| match &dep.target {
                Target::Member(name) => places.get(name.as_str()).copied(),
                Target::Crate if cargo_edge(dep) => places.get(package.name.as_str()).copied(),
                // No native lock holds the edge to a member, which an entry can also name by its path.
                Target::External(_, _, Source::Path(_)) => match binding(view, &lookup, package, dep)? {
                    (_, Bind::Member(name)) => places.get(name.as_str()).copied(),
                    (_, Bind::Record(_)) => None,
                },
                Target::External(..) | Target::Crate => None,
            });
            Locked {
                name: &package.name,
                version: package.version.as_deref().unwrap_or("0.0.0"),
                source: None,
                checksum: None,
                deps: bound.chain(named).collect(),
            }
        })
        .collect();
    packages.extend(records.iter().map(|record| Locked {
        name: &record.name,
        version: &record.version,
        source: match &record.source {
            Source::Registry(name) => Some(registry(view, name)),
            Source::Git { url, reference } => Some(Cow::Owned(git_source(url, reference, record.revision.as_deref()))),
            Source::Path(_) => None,
        },
        checksum: (record.checksum.as_deref()).map(|checksum| checksum.trim_start_matches("sha256:")),
        deps: record.deps.iter().filter_map(index).collect(),
    }));
    // Each package that a manifest of the project declares for a member or a path package, by the name of that one.
    let mut declared: FastMap<&str, Vec<&str>> = FastMap::default();
    for package in view.packages.iter().filter(|package| !package.tree) {
        let names = (package.deps.iter()).filter_map(|dep| match &dep.target {
            Target::Member(name) | Target::External(name, ..) => Some(name.as_str()),
            Target::Crate => None,
        });
        declared.entry(&package.name).or_default().extend(names);
    }
    keep(&mut packages, held, &declared);
    packages
}

/// Adds to `packages`, the packages of the native locks, what the `Cargo.lock` `held` of the project binds beyond
/// them. Cargo locks an optional dependency that no feature enables when an enabled feature names it as
/// `dep?/feature`. No build reaches such a package, so no native lock binds it, and `cargo --locked` refuses a
/// `Cargo.lock` with no record of it. The file that the project holds keeps the version of each one.
///
/// A native package takes the edges of its package in `held`: a package with no source by its name, and each other
/// one by its name, version, and source, because another version has other edges. The native lock decides each edge
/// to a name that a package with no source binds, and to a compatibility line of a name that a record binds. So a
/// record keeps its edge to another line of that name, as Cargo binds a renamed dependency of another line beside it.
/// A package with no source, a member or a path package, takes an edge only to a package that its manifest names in
/// `declared`, so a dependency that the manifest lost leaves. An edge to a compatibility line that a native record holds goes to that record, as Cargo binds one version
/// of a line. Each other package that an edge reaches stays as `held` has it, with its own edges. A package of `held`
/// that no such edge reaches leaves.
///
/// A record keeps its edges of `held` while its version stays, because the view holds no manifest of it. So after a
/// change of the features that reach it, `held` can name an edge that Cargo locks no more, and after a move of its
/// version, `held` names no edge of it. Cargo completes the file in both cases, and the export keeps what it writes.
fn keep<'v>(packages: &mut Vec<Locked<'v>>, held: &'v [Held], declared: &FastMap<&str, Vec<&str>>) {
    if held.is_empty() {
        return;
    }
    // The line of a package: its name, its bucket, and its source. A package with no source, a member or a path
    // package, has one line.
    let line = |name: &'v str, bucket: Option<Bucket>, source: Option<&str>| {
        (name, bucket.filter(|_| source.is_some()), source.map(str::to_owned))
    };
    let native = packages.len();
    let bucket = |version: &str| Version::parse(version).ok().map(|version| version.compat_bucket());
    let mut lines: FastMap<(&str, Option<Bucket>, Option<String>), usize> = FastMap::default();
    for (at, package) in packages.iter().enumerate() {
        (lines.entry(line(package.name, bucket(package.version), package.source.as_deref()))).or_insert(at);
    }
    // The place in `packages` of each package of `held`: the native package of its line, else its own once an edge
    // reaches it.
    let mut placed: Vec<Option<usize>> = (held.iter())
        .map(|package| {
            let keyed = line(&package.name, Some(package.bucket), package.source.as_deref());
            lines.get(&keyed).copied()
        })
        .collect();
    let mut pending: Vec<(usize, usize)> = (placed.iter().enumerate())
        .filter_map(|(from, to)| {
            let to = (*to)?;
            (held[from].source.is_none() || packages[to].version == held[from].version).then_some((to, from))
        })
        .collect();
    while let Some((to, from)) = pending.pop() {
        let bound: Vec<(&str, Option<Bucket>)> = match to < native {
            true => (packages[to].deps.iter())
                .map(|&dep| (packages[dep].name, bucket(packages[dep].version)))
                .collect(),
            false => Vec::new(),
        };
        let named = match to < native && packages[to].source.is_none() {
            true => declared.get(packages[to].name),
            false => None,
        };
        for &target in &held[from].deps {
            let package = &held[target];
            let record = packages[to].source.is_some();
            if (bound.iter()).any(|&(name, line)| name == package.name && (!record || line == Some(package.bucket)))
                || named.is_some_and(|named| !named.contains(&package.name.as_str()))
            {
                continue;
            }
            let at = match placed[target] {
                Some(at) => at,
                None => {
                    packages.push(package.locked(Vec::new()));
                    placed[target] = Some(packages.len() - 1);
                    pending.push((packages.len() - 1, target));
                    packages.len() - 1
                }
            };
            packages[to].deps.push(at);
        }
    }
}

/// The text of the root `Cargo.lock` of the export, which holds `packages`, in format `version`. With `--locked`, Cargo
/// keeps a file that binds the packages of its resolve, whatever the format, the order, and the line endings of the file.
/// So when the file `held` binds each package of `packages`, with its version, source, checksum, and dependencies, and
/// no other package, the export keeps its text.
fn lock_text(packages: &[Locked<'_>], held: &HeldLock, version: u8) -> String {
    if binds(held, packages) {
        held.text.clone()
    } else {
        text(packages, version, "Cargo")
    }
}

/// Whether `held` binds each package of `packages` and no other one, each with its version, source, checksum, and
/// dependencies.
fn binds(held: &HeldLock, packages: &[Locked<'_>]) -> bool {
    // A package by its name, its version, and its source, with its checksum and the package of each dependency.
    type Id<'p> = (&'p str, &'p str, Option<&'p str>);
    fn bound<'p>(packages: &'p [Locked<'_>]) -> Vec<(Id<'p>, Option<&'p str>, Vec<Id<'p>>)> {
        let id = |package: &'p Locked<'_>| (package.name, package.version, package.source.as_deref());
        let mut bound: Vec<_> = (packages.iter())
            .map(|package| {
                let mut deps: Vec<_> = package.deps.iter().map(|&at| id(&packages[at])).collect();
                deps.sort_unstable();
                deps.dedup();
                (id(package), package.checksum, deps)
            })
            .collect();
        bound.sort_unstable();
        bound
    }
    let file: Vec<Locked<'_>> = (held.packages.iter())
        .map(|package| package.locked(package.deps.clone()))
        .collect();
    held.whole && bound(&file) == bound(packages)
}

/// The text of a `Cargo.lock` of format `version`, 3 or 4, that holds `packages`: each package by name, version, and
/// source, with its dependencies as Cargo writes them. Format 4 encodes Git query values. Its header
/// names `writer`, the program that writes the lock.
fn text<'p>(packages: &'p [Locked<'_>], version: u8, writer: &str) -> String {
    let spelled = |source: &'p str| match version {
        4.. => git_query(source, true),
        _ => Cow::Borrowed(source),
    };
    let mut order: Vec<&Locked<'_>> = packages.iter().collect();
    order.sort_by_cached_key(|package| {
        let version = Version::parse(package.version).ok();
        (package.name, version, source_order(package.source.as_deref()))
    });
    // A dependency is its name, with its version when two packages have the name, and its source when two have both. A
    // path package has no source.
    let mut names: FastMap<&str, usize> = FastMap::default();
    let mut versions: FastMap<(&str, &str), usize> = FastMap::default();
    for package in packages {
        *names.entry(package.name).or_default() += 1;
        *versions.entry((package.name, package.version)).or_default() += 1;
    }
    let named = |package: &'p Locked<'_>| {
        let (name, version) = (package.name, package.version);
        match (names[name], versions[&(name, version)], &package.source) {
            (1, ..) => Cow::Borrowed(name),
            (_, 1, _) | (.., None) => Cow::Owned(format!("{name} {version}")),
            (.., Some(source)) => Cow::Owned(format!("{name} {version} ({})", spelled(without_commit(source)))),
        }
    };
    let mut text = format!(
        "# This file is automatically @generated by {writer}.\n# It is not intended for manual editing.\nversion = {version}\n"
    );
    for package in order {
        writeln!(
            text,
            "\n[[package]]\nname = {}\nversion = {}",
            toml::quote(package.name),
            toml::quote(package.version)
        )
        .unwrap_or_default();
        let source = package.source.as_deref().map(spelled);
        for (key, value) in [("source", source.as_deref()), ("checksum", package.checksum)] {
            if let Some(value) = value {
                writeln!(text, "{key} = {}", toml::quote(value)).unwrap_or_default();
            }
        }
        let mut deps: Vec<&Locked<'_>> = package.deps.iter().map(|&dep| &packages[dep]).collect();
        deps.sort_unstable_by_key(|dep| (dep.name, dep.version, source_order(dep.source.as_deref())));
        let mut deps: Vec<Cow<'_, str>> = deps.into_iter().map(named).collect();
        deps.dedup();
        if !deps.is_empty() {
            text.push_str("dependencies = [\n");
            for dep in deps {
                writeln!(text, " {},", toml::quote(&dep)).unwrap_or_default();
            }
            text.push_str("]\n");
        }
    }
    text
}

/// The order of Cargo for the sources of one name and version: none, a registry, then Git by its reference (a tag, a
/// branch, a revision, the default branch) and its URL.
fn source_order(source: Option<&str>) -> (usize, &str, &str) {
    let source = source.map_or("", without_commit);
    let Some(git) = source.strip_prefix("git+") else {
        return (0, "", source);
    };
    let (url, query) = git.split_once('?').unwrap_or((git, ""));
    let kinds = ["tag=", "branch=", "rev="];
    let kind = kinds.iter().position(|kind| query.starts_with(kind));
    (1 + kind.unwrap_or(kinds.len()), query, url)
}

#[cfg(test)]
mod tests;
