//! The walk of the configuration of Cargo and rustup that a build of Cargo at the root reads.

use super::table;
use super::table::Disposition;
use super::{Line, Lines, line, split};
use crate::{
    diagnostic::Diagnostic,
    engine::{
        Cx, Failure, Query,
        inputs::{DirEntries, Env, EnvNames, Home, PathKind, RealPath},
    },
    format::toml::{Document, Value, edit::Comments, quote},
    model::hash::FastSet,
    project::{
        cargo::{self, CargoManifest, load},
        discover::{self, display},
    },
    sys::{fs::EntryKind, rt::Bytes},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// Cargo and rustup configuration for a Cargo build at the root. Includes what [`walk`] reads and the
/// documents of its files.
pub(super) struct Inherited<'t> {
    /// Whether Cargo gives development builds line tables by default.
    pub(super) line_tables: bool,
    /// Whether the selected Cargo accepts nightly configuration.
    pub(super) nightly: bool,
    /// The toolchain file of the root that rustup reads, by its name, and its comments.
    pub(super) toolchain: Option<(&'t str, Toolchain<'t>, Comments)>,
    /// Each Cargo configuration file of the walk, by its name.
    pub(super) configs: Vec<(&'t str, Document<'t>)>,
    /// The `[profile]` and `[patch]` of the configuration file of the root, in the form of `Cargo.toml`.
    pub(super) config: CargoManifest,
    /// Each path of `paths` of the configuration file of the root, with its packages ([`CargoPaths`]).
    pub(super) paths: Vec<(String, Vec<(String, String)>)>,
    /// The full-lock policy of the Cargo workspace.
    pub(super) supply: String,
    /// The configuration of Nextest of the root, when it exists.
    pub(super) nextest: Option<&'t [u8]>,
    /// The name of each absolute directory that a path of the manifests names outside the spelling of the root
    /// ([`crate::project::cargo::Context::spelled`]).
    pub(super) spelled: Vec<(PathBuf, String)>,
    pub(super) walk: &'t Walk,
}

/// What a build of Cargo at the root reads of the configuration of Cargo and rustup.
pub(super) struct Walk {
    /// The sysroot selected by rustup for the source workspace, when its location is known.
    pub(super) rustup: Option<PathBuf>,
    /// The toolchain file of the root that rustup reads.
    pub(super) toolchain: Option<Read>,
    /// The channel of the toolchain file of the package of `cargo fuzz init` that is the root of its own workspace.
    pub(super) fuzz: Option<String>,
    /// The `rust-toolchain.toml` of the root when rustup reads `rust-toolchain`: the export writes over it.
    pub(super) shadowed: Option<Read>,
    /// Cargo configuration files read for a root build, in precedence order. Starts at the root, proceeds through
    /// ancestors, and ends at Cargo home.
    pub(super) configs: Vec<Read>,
    /// Whether the first of `configs` is in the root.
    pub(super) project: bool,
    /// Each variable that the environment sets and the import reads ([`read`]), by name, with its value.
    pub(super) variables: Vec<(String, String)>,
    /// A line for each file and each override that the import reads and does not translate.
    pub(super) report: Vec<Line>,
}

/// The keys of the Cargo configuration that a variable of another name sets, each with its variables from the highest
/// precedence. Each other key has one variable: `CARGO_` and its path in capitals, with `_` for each `.` and `-`.
pub(super) const ALIASES: [(&str, &[&str]); 7] = [
    (
        "build.rustflags",
        &["CARGO_ENCODED_RUSTFLAGS", "RUSTFLAGS", "CARGO_BUILD_RUSTFLAGS"],
    ),
    (
        "build.rustdocflags",
        &["CARGO_ENCODED_RUSTDOCFLAGS", "RUSTDOCFLAGS", "CARGO_BUILD_RUSTDOCFLAGS"],
    ),
    ("build.rustc", &["RUSTC", "CARGO_BUILD_RUSTC"]),
    ("build.rustdoc", &["RUSTDOC", "CARGO_BUILD_RUSTDOC"]),
    ("build.rustc-wrapper", &["RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER"]),
    (
        "build.rustc-workspace-wrapper",
        &["RUSTC_WORKSPACE_WRAPPER", "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER"],
    ),
    ("build.target-dir", &["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"]),
];

/// The variables that set the key at `path` of the Cargo configuration, from the highest precedence ([`ALIASES`]).
pub(super) fn setters(path: &[&str]) -> Vec<String> {
    let key = path.join(".");
    match ALIASES.iter().find(|(aliased, _)| *aliased == key) {
        Some((_, names)) => names.iter().map(|name| (*name).to_owned()).collect(),
        None => vec![table::setter(&key)],
    }
}

/// Whether the import reads the variable `name`: it has a row, and subrosa does not read it as Cargo does.
fn read(name: &str) -> bool {
    (ALIASES.iter()).any(|(_, names)| names.contains(&name))
        || table::variable(name).is_some_and(|row| !matches!(row.disposition, Disposition::Contract))
}

/// Whether `variables` holds the variable `name`.
pub(super) fn set(variables: &[(String, String)], name: &str) -> bool {
    variables.iter().any(|(variable, _)| variable == name)
}

/// Whether `document` holds a value at `path` that is not a table.
pub(super) fn sets(document: &Document<'_>, path: &[&str]) -> bool {
    let mut table = document.root();
    for (at, key) in path.iter().enumerate() {
        match document.get(table, key).map(|node| &node.value) {
            Some(Value::Table(next)) => table = next,
            Some(_) => return at + 1 == path.len(),
            None => return false,
        }
    }
    false
}

/// Adds the line of the variable `name` with `value`. subrosa reads no variable of Cargo, and a project holds
/// no setting of the environment, so the import writes none. A variable that sets a key of the Cargo configuration
/// takes the row of that key, and each variable that sets `build.rustflags` takes the row of `RUSTFLAGS`.
pub(super) fn variable_line(lines: &mut Lines<'_>, (name, value): (&str, &str)) {
    if name == "CARGO_BUILD_TARGET" {
        return lines.machine(&[name], &format!("pass `--target {value}` to the command"));
    }
    let key = (ALIASES.iter()).find_map(|(key, names)| names.contains(&name).then_some(*key));
    let row = match key {
        Some("build.rustflags") => table::variable("RUSTFLAGS"),
        Some(key) => table::config(&key.split('.').collect::<Vec<_>>()),
        None => table::variable(name),
    };
    match row {
        Some(row) if name.starts_with(&table::setter("alias.")) => lines.alias(&[name], row, Some(split(value))),
        Some(row) => lines.row(&[name], row, Some(&quote(value))),
        None => {}
    }
    // The line names the typed home of each flag that has one, as each build does.
    if key == Some("build.rustflags")
        && let Some(line) = lines.report.last_mut()
        && let Some(homes) = crate::project::ignored(&value.replace('\x1f', " "))
    {
        line.diagnostic.notes.extend(homes.notes.iter().cloned());
    }
}

/// A toolchain file as rustup reads it.
pub(super) enum Toolchain<'t> {
    /// The legacy form of `rust-toolchain`: one line, which names a channel.
    Channel(&'t str),
    Document(Document<'t>),
}

impl Toolchain<'_> {
    pub(super) fn channel(&self) -> Option<&str> {
        match self {
            Self::Channel(name) => Some(name),
            Self::Document(doc) => doc
                .table(doc.root(), "toolchain")
                .ok()
                .flatten()
                .and_then(|table| doc.string(table, "channel").ok().flatten()),
        }
    }

    /// Each key of the file but the channel.
    fn others(&self) -> Vec<&str> {
        let Self::Document(doc) = self else {
            return Vec::new();
        };
        let table = doc.table(doc.root(), "toolchain").ok().flatten();
        (table.into_iter().flat_map(|table| doc.entries(table)))
            .map(|(key, _)| &*key.name)
            .filter(|key| *key != "channel")
            .collect()
    }

    /// The local path or channel that rustup takes from this file.
    fn selected(&self, base: &Path) -> Option<PathBuf> {
        if let Self::Document(doc) = self
            && let Some(table) = doc.table(doc.root(), "toolchain").ok().flatten()
            && let Some(path) = doc.string(table, "path").ok().flatten()
        {
            return Some(base.join(path));
        }
        self.channel().map(PathBuf::from)
    }
}

/// A Cargo or rustup configuration file read by import. Holds its report path, bytes, and whether its name lacks
/// `.toml`.
pub(super) struct Read {
    pub(super) file: String,
    pub(super) bytes: Arc<Bytes>,
    plain: bool,
}

impl Read {
    /// The file as a TOML document.
    ///
    /// # Errors
    ///
    /// SR1001 when it is not UTF-8, with the offset of the first bad byte, or not TOML, with the span of the error.
    pub(super) fn document(&self) -> Result<Document<'_>, Failure> {
        let text = discover::text(&self.file, &self.bytes)?;
        discover::parse(&self.file, text).map_err(|error| vec![error])
    }

    /// The file as rustup reads a toolchain file: one line of `rust-toolchain` names a channel, and each other text is
    /// TOML.
    ///
    /// # Errors
    ///
    /// As [`Read::document`].
    pub(super) fn toolchain(&self) -> Result<Toolchain<'_>, Failure> {
        let text = discover::text(&self.file, &self.bytes)?;
        if self.plain && text.lines().count() == 1 {
            return Ok(Toolchain::Channel(text.trim()));
        }
        (discover::parse(&self.file, text).map(Toolchain::Document)).map_err(|error| vec![error])
    }
}

/// The tool and the two forms of its configuration file: Cargo in a `.cargo` directory, and rustup.
type Forms = (&'static str, [&'static str; 2]);
const CARGO: Forms = ("Cargo", ["config", "config.toml"]);
const RUSTUP: Forms = ("rustup", ["rust-toolchain", "rust-toolchain.toml"]);

/// The file of `forms` in `dir` that its tool reads: the form without `.toml` when it is a file, else the other form.
/// When both exist, SR3002 names the other one. The report shows each path in the root as `shown`, the
/// directory from the root, and each other path as it is.
///
/// # Errors
///
/// SR0012 for a file that exists but cannot be read.
async fn chosen(
    r: &mut impl crate::engine::Reads,
    (dir, shown): (&Path, Option<&str>),
    (tool, [plain, toml]): Forms,
    report: &mut Vec<Line>,
) -> Result<Option<Read>, Failure> {
    let file = |form| match shown {
        Some(shown) => display(Path::new(shown), form),
        None => dir.join(form).display().to_string(),
    };
    let Some(bytes) = r.read(&dir.join(plain)).await? else {
        let bytes = r.read(&dir.join(toml)).await?;
        return Ok(bytes.map(|bytes| Read {
            file: file(toml),
            bytes,
            plain: false,
        }));
    };
    if r.get::<PathKind>(&dir.join(toml)).await?.is_some() {
        let why = format!("{tool} reads only `{plain}` when both exist, and so does the import");
        report.push(unread(&file(toml), why));
    }
    Ok(Some(Read {
        file: file(plain),
        bytes,
        plain: true,
    }))
}

/// Whether the toolchain file of the Cargo checkout at `root` names a nightly channel. It reads no file above the root.
pub(in crate::project) async fn selects_nightly(
    r: &mut impl crate::engine::Reads,
    root: &Path,
) -> Result<bool, Failure> {
    let file = chosen(r, (root, Some("")), RUSTUP, &mut Vec::new()).await?;
    let toolchain = file.as_ref().map(Read::toolchain).transpose()?;
    Ok((toolchain.as_ref())
        .and_then(Toolchain::channel)
        .is_some_and(|channel| channel.starts_with("nightly")))
}

/// Read only the root configuration that supplies imported lint flags. Never select a toolchain here.
#[cfg(feature = "toolchain")]
pub(in crate::project) async fn lint_flags(
    cx: &mut Cx<'_>,
    root: &Path,
) -> Result<(String, Vec<cargo::CargoLint>), Failure> {
    let mut report = Vec::new();
    let Some(config) = chosen(cx, (&root.join(".cargo"), Some(".cargo")), CARGO, &mut report).await? else {
        return Ok(Default::default());
    };
    let flags = super::committed(&config.file, &config.document()?, &mut report);
    if let Some(flag) = flags.omitted_lint {
        return Err(vec![Diagnostic::error(
            "SR8102",
            format!("cannot determine the Cargo lint policy because import omits {flag}"),
        )]);
    }
    Ok((config.file, flags.lints))
}

/// SR3002: the import takes nothing from the file `file`, for the reason `why`.
fn unread(file: &str, why: String) -> Line {
    let diagnostic = Diagnostic::warning("SR3002", format!("`{file}` is not imported")).note(why);
    Line {
        file: file.to_owned(),
        key: String::new(),
        diagnostic,
    }
}

/// Configuration for a Cargo build at `root`. Includes Cargo and rustup files at the root, between the
/// root and members, and above the root. Includes Cargo and rustup homes, and `env` variables. `apart` says whether the
/// package of `cargo fuzz init` is the root of its own workspace. Below the root, the
/// listing of each directory names its files, so a directory without one costs no probe. Above the root, each pair of
/// forms costs two probes.
///
/// # Errors
///
/// SR0012 means an existing file cannot be read. SR1001 means a file is not UTF-8 or TOML. SR0016 means a variable is
/// not UTF-8.
pub(super) async fn walk(
    r: &mut impl crate::engine::Reads,
    root: &Path,
    (members, apart): (&[cargo::Member], bool),
) -> Result<Walk, Failure> {
    let (mut report, mut fuzz) = (Vec::new(), None);
    // rustup takes `RUSTUP_TOOLCHAIN` over each override and each toolchain file.
    let mut selected = variable(r, "RUSTUP_TOOLCHAIN").await?.map(PathBuf::from);
    let pinned = selected.is_some();
    let rustup_home = (*r.get::<Home>(&("RUSTUP_HOME".into(), ".rustup".into())).await?).clone();
    let settings = match rustup_home.as_deref().filter(|_| !pinned) {
        Some(dir) => overrides(r, dir).await?,
        None => Rustup::default(),
    };
    let overridden = |dir: &Path| settings.overrides.iter().find(|(path, _)| path == dir);
    let [config, toolchain] = listed(r, (root, ""), &mut report).await?;
    let shadowed = match toolchain.as_ref().filter(|read| read.plain) {
        Some(_) => (r.read(&root.join(RUSTUP.1[1])).await?).map(|bytes| Read {
            file: RUSTUP.1[1].to_owned(),
            bytes,
            plain: false,
        }),
        None => None,
    };
    // Each directory from the root to a member, below the root.
    let mut dirs: Vec<&str> = (members.iter())
        .flat_map(|member| {
            let dir = &member.dir;
            (dir.match_indices('/').filter_map(|(at, _)| dir.get(..at))).chain([dir.as_str()])
        })
        .filter(|dir| !dir.is_empty())
        .collect();
    dirs.sort_unstable();
    dirs.dedup();
    for dir in dirs {
        let [config, toolchain] = listed(r, (root, dir), &mut report).await?;
        if let Some(read) = config {
            read.document()?;
            let why = format!("Cargo reads it only when it runs inside `{dir}`");
            report.push(unread(&read.file, why));
        }
        let why = format!(
            "rustup takes it only when Cargo runs inside `{dir}`. A lock domain can name the compiler of its members: \
             `[domains.<name>] toolchain`"
        );
        let overridden = !pinned && overridden(&root.join(dir)).is_some();
        if overridden {
            report.push(line("SR3002", &settings.file, format!("the override of `{dir}`"), &why));
        }
        if let Some(read) = &toolchain {
            let parsed = read.toolchain()?;
            if let Some(channel) = parsed.channel().filter(|_| apart && dir == super::FUZZ) {
                fuzz = Some(channel.to_owned());
                let why = "a lock domain names only the release of its compiler";
                let others = parsed.others().into_iter().map(|key| format!("`toolchain.{key}`"));
                report.extend(others.map(|key| line("SR3002", &read.file, key, why)));
            } else if !pinned && !overridden {
                report.push(unread(&read.file, why));
            }
        }
    }
    let mut configs: Vec<Read> = config.into_iter().collect();
    let project = !configs.is_empty();
    for dir in root.ancestors().skip(1) {
        configs.extend(chosen(r, (&dir.join(".cargo"), None), CARGO, &mut report).await?);
    }
    if let Some(home) = (*r.get::<Home>(&("CARGO_HOME".into(), ".cargo".into())).await?).clone()
        && !root.ancestors().any(|dir| dir.join(".cargo") == home)
    {
        configs.extend(chosen(r, (&home, None), CARGO, &mut report).await?);
    }
    // rustup takes the first override or toolchain file from the root up, and the override of a directory first.
    let why = "subrosa takes the toolchain only from the root `[toolchain]`";
    for dir in root.ancestors().filter(|_| !pinned) {
        if let Some((_, channel)) = overridden(dir) {
            selected = Some(channel.clone());
            report.push(line(
                "SR3002",
                &settings.file,
                format!("the override of `{}`", dir.display()),
                why,
            ));
            break;
        }
        if dir == root {
            if let Some(read) = &toolchain {
                selected = read.toolchain()?.selected(dir);
                break;
            }
        } else if let Some(read) = chosen(r, (dir, None), RUSTUP, &mut report).await? {
            selected = read.toolchain()?.selected(dir);
            let below = format!("rustup reads it in each directory below `{}`, and {why}", dir.display());
            report.push(unread(&read.file, below));
            break;
        }
    }
    let names = r.get::<EnvNames>(&String::new()).await?;
    let mut variables = Vec::new();
    for name in names.iter().filter(|name| read(name)) {
        if let Some(value) = variable(r, name).await? {
            variables.push((name.clone(), value));
        }
    }
    let rustup = selected.or(settings.default).and_then(|name| {
        if name.is_absolute() {
            return Some(name);
        }
        let dir = rustup_home?.join("toolchains");
        let host = settings.host.or_else(crate::toolchain::host)?;
        let name = name.to_str()?;
        Some(
            if crate::toolchain::manifest(name).is_some() && !name.ends_with(&host) {
                dir.join(format!("{name}-{host}"))
            } else {
                dir.join(name)
            },
        )
    });
    Ok(Walk {
        rustup,
        toolchain,
        fuzz,
        shadowed,
        configs,
        project,
        variables,
        report,
    })
}

/// The Cargo configuration and the toolchain file of `dir` below the absolute `root`, each that the listing of `dir`
/// names, as [`chosen`] takes them.
///
/// # Errors
///
/// SR0012 for a file that exists but cannot be read.
async fn listed(
    r: &mut impl crate::engine::Reads,
    (root, dir): (&Path, &str),
    report: &mut Vec<Line>,
) -> Result<[Option<Read>; 2], Failure> {
    let path = root.join(dir);
    let entries = r.get::<DirEntries>(&path).await?;
    let has = |name: &str| entries.iter().flatten().any(|entry| entry.name == name);
    let (rustup, cargo) = (RUSTUP.1.iter().any(|form| has(form)), has(".cargo"));
    let toolchain = match rustup {
        true => chosen(r, (&path, Some(dir)), RUSTUP, report).await?,
        false => None,
    };
    let cargo_dir = display(Path::new(dir), ".cargo");
    let config = match cargo {
        true => chosen(r, (&path.join(".cargo"), Some(&cargo_dir)), CARGO, report).await?,
        false => None,
    };
    Ok([config, toolchain])
}

/// The value of the variable `name`, which the engine reads.
///
/// # Errors
///
/// SR0016 when it is not UTF-8.
async fn variable(r: &mut impl crate::engine::Reads, name: &str) -> Result<Option<String>, Failure> {
    Ok((*r.get::<Env>(&name.to_owned()).await?).clone())
}

/// The source selection recorded in rustup settings.
#[derive(Default)]
struct Rustup {
    file: String,
    default: Option<PathBuf>,
    host: Option<String>,
    overrides: Vec<(PathBuf, PathBuf)>,
}

/// The directories that `rustup override set` gives a toolchain, from `settings.toml` in the home of rustup, and that
/// file as the report shows it.
///
/// # Errors
///
/// SR0012 means an existing file cannot be read. SR1001 means a file is not UTF-8 or TOML. SR0016 means a variable is
/// not UTF-8.
async fn overrides(r: &mut impl crate::engine::Reads, home: &Path) -> Result<Rustup, Failure> {
    let path = home.join("settings.toml");
    let Some(bytes) = r.read(&path).await? else {
        return Ok(Default::default());
    };
    let read = Read {
        file: path.display().to_string(),
        bytes,
        plain: false,
    };
    let document = read.document()?;
    let table = document.table(document.root(), "overrides").ok().flatten();
    let overrides = (table.into_iter().flat_map(|table| document.entries(table)))
        .filter_map(|(dir, value)| {
            let Value::String(channel) = &value.value else {
                return None;
            };
            Some((PathBuf::from(dir.name.as_ref()), PathBuf::from(channel.as_ref())))
        })
        .collect();
    let setting = |name| document.string(document.root(), name).ok().flatten();
    Ok(Rustup {
        file: read.file.clone(),
        default: setting("default_toolchain").map(PathBuf::from),
        host: setting("default_host_triple").map(str::to_owned),
        overrides,
    })
}

/// The packages of the path `path` of `paths` below the absolute `root`, as Cargo takes them from the root:
/// each directory at or below the path with a `Cargo.toml` of a
/// `[package]`, by its directory from the root and its name, in the order of a walk by name. The walk goes on below a
/// package and below a virtual manifest. Below the path, it takes no link, no hidden directory, and no directory with
/// `.git`. It takes no `target` beside a `Cargo.toml`. A manifest that does not read is no package.
///
/// # Errors
///
/// SR0012 for a file that exists but cannot be read.
#[derive(Debug)]
pub(in crate::project) struct CargoPaths;

impl Query for CargoPaths {
    const NAME: &'static str = "CargoPaths";
    type Key = (PathBuf, String);
    type Value = Vec<(String, String)>;

    async fn compute(cx: &mut Cx<'_>, (root, path): &(PathBuf, String)) -> Result<Vec<(String, String)>, Failure> {
        let path = path.as_str();
        let top = root.join(path);
        let beside = match top.parent().filter(|_| top.ends_with("target")) {
            Some(parent) => (cx.get::<PathKind>(&parent.join("Cargo.toml")).await?).is_some(),
            None => false,
        };
        // Each directory to read: its path as a `[patch]` entry writes it, and whether its parent holds a `Cargo.toml`.
        let mut pending = vec![(path.to_owned(), beside)];
        let mut found = Vec::new();
        let mut seen = FastSet::default();
        while let Some((dir, beside)) = pending.pop() {
            if beside && Path::new(&dir).ends_with("target") {
                continue;
            }
            let listing = cx.get::<DirEntries>(&root.join(&dir)).await?;
            let has = |name: &str| listing.iter().flatten().any(|entry| entry.name == name);
            if dir != path && has(".git") {
                continue;
            }
            let manifest = has("Cargo.toml");
            if manifest {
                nested(cx, root, dir.clone(), &mut seen, &mut found).await?;
            }
            // The walk of Cargo enters no link, and a link is no directory in the listing.
            let below = (listing.iter().flatten())
                .filter(|entry| entry.kind == EntryKind::Dir)
                .filter_map(|entry| entry.name.to_str())
                .filter(|name| !name.starts_with('.'));
            for name in below.collect::<Vec<_>>().into_iter().rev() {
                let child = match dir.is_empty() {
                    true => name.to_owned(),
                    false => format!("{}/{name}", dir.trim_end_matches('/')),
                };
                pending.push((child, manifest));
            }
        }
        Ok(found)
    }
}

/// Adds each package at `dir` and each package that its path dependencies name, as Cargo's `read_nested_packages` does.
/// The directory walk has its own exclusions. An explicit dependency can name a package outside that walk.
async fn nested(
    cx: &mut Cx<'_>,
    root: &Path,
    dir: String,
    seen: &mut FastSet<PathBuf>,
    found: &mut Vec<(String, String)>,
) -> Result<(), Failure> {
    let mut pending = vec![dir];
    while let Some(dir) = pending.pop() {
        let real = cx.get::<RealPath>(&root.join(&dir)).await?;
        if let Some(real) = &*real
            && !seen.insert(real.clone())
        {
            continue;
        }
        let Some(bytes) = cx.read(&root.join(&dir).join("Cargo.toml")).await? else {
            load(cx, root, Path::new(&dir)).await?;
            continue;
        };
        let Ok(manifest) = cargo::read(Path::new(&dir), &bytes) else {
            continue;
        };
        let Some(package) = &manifest.package else {
            continue;
        };
        found.push((dir.clone(), package.name.clone()));
        let above = match manifest.workspace.is_none() && manifest.deps.iter().any(|dep| dep.workspace) {
            true => cargo::workspace_above(cx, root, Path::new(&dir), None).await?,
            false => None,
        };
        let workspace = manifest
            .workspace
            .as_ref()
            .or_else(|| above.as_ref().map(|(_, workspace)| workspace));
        let base = above.as_ref().map_or_else(|| Path::new(&dir), |(dir, _)| dir.as_path());
        for dep in manifest.deps.iter().rev() {
            if let Some(path) = cargo::path_of(dep, cargo::shared(dep, workspace), (Path::new(&dir), base)) {
                pending.push(path);
            }
        }
    }
    Ok(())
}
