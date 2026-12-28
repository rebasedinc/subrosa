//! The archive of a package: the files of its commit (`files.rs`), its published `Cargo.toml` and `Cargo.lock`, the tar of
//! them, and the gzip member, as a blob of the store.

use std::{
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

mod files;

use super::Listed;
use crate::{
    diagnostic::Diagnostic,
    digest::{self, B3, B3Stream, Sha256, Sha256Stream},
    engine::{
        Cx, Failure, Query, Value,
        inputs::{Executable, PathKind},
    },
    exec::{Built, Report, Shared},
    format::{
        gzip, json,
        lock::name_of,
        state::{Decoder, Persist, Writer, persist},
        tar,
    },
    plan::{Lowered, Plan, Request},
    project::{self, CrateKind, Load, Resolve, Root},
    store::{Backend as _, Look, Store},
    sys::fs::{normal, slashed},
    toolchain::Mode,
    view::{
        self,
        cargo::{Published, Raised},
    },
};
pub(crate) use files::{Files, cargo_lists, hidden};

/// The format of an archive of subrosa. A changed rule of its tar, its gzip member or its deflate stream raises it.
pub(crate) const FORMAT: u8 = 2;

/// The file at the top of an archive that names its commit, as Cargo writes it.
pub(super) const COMMIT: &str = ".cargo_vcs_info.json";

/// The archive of a member, keyed by the root, its name with the registry that the command names and the [`Listings`] of
/// the command, the check plan of the command (step 1), the store, whether the store keeps its blob, and the [`Unraised`]
/// requirements. `--list` keeps no blob.
#[derive(Debug)]
pub(crate) struct Packaged;

/// What the index of a registry lists now for each member of a published `Cargo.lock`: the registry, the
/// name of the member, and its versions in the index. `sr package` reads them past each cache.
pub(crate) type Listings = Vec<(String, String, Listed)>;

/// Each member with the packages whose requirement its published form takes as its manifest writes it. Every other
/// requirement rises to the version that the lock tested.
pub(crate) type Unraised = Vec<(String, Vec<String>)>;

/// The archive of one package, with each entry. The store holds its bytes as a blob.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Archive {
    /// The name of the package.
    pub name: String,
    /// Its version.
    pub version: String,
    /// The registry that its `publish` names.
    pub registry: String,
    /// The BLAKE3 of the bytes of the archive, which names its blob.
    pub blob: B3,
    /// The SHA-256 of the bytes of the archive: the checksum of a registry.
    pub sha256: Sha256,
    /// The bytes of the archive.
    pub length: u64,
    /// The bytes of the tar in the archive.
    pub tar: u64,
    /// Each file, in byte order of its path.
    pub entries: Vec<Entry>,
    /// Its line in the index of its registry, as the registry writes it from the metadata of a publish.
    pub line: String,
    /// The metadata of its publish, as the web API of Cargo takes it.
    pub metadata: String,
    /// Each requirement that its `Cargo.toml` raises to a version of the lock.
    pub raised: Vec<Raised>,
}

/// One file of an archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Its path in the archive, below `<name>-<version>/`.
    pub path: String,
    /// Its file relative to the root with `/`, or `None` for a file that subrosa generates.
    pub source: Option<String>,
    /// The rule that selects it.
    pub reason: Reason,
    /// The BLAKE3 of its bytes.
    pub digest: B3,
    /// The count of its bytes.
    pub size: u64,
    /// Whether its owner can execute it: mode 0o755, else 0o644.
    pub executable: bool,
}

/// Why an archive holds a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reason {
    /// A file of the commit, for a package with no `include`.
    Default,
    /// A file that `include` takes.
    Include,
    /// The readme of the package.
    Readme,
    /// The file of `license-file`.
    License,
    /// A file that subrosa generates: `Cargo.toml`, `Cargo.lock`, and `.cargo_vcs_info.json`.
    Generated,
}

impl Reason {
    /// The rules, in the order of the declaration.
    const ALL: [Self; 5] = [
        Self::Default,
        Self::Include,
        Self::Readme,
        Self::License,
        Self::Generated,
    ];

    /// The name of the rule, as the `file` record gives it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Include => "include",
            Self::Readme => "readme",
            Self::License => "license",
            Self::Generated => "generated",
        }
    }
}

/// The registry that the publishable package `package` publishes to: `named`, the registry that the command names,
/// else the one that its `publish` names.
///
/// # Errors
///
/// SR4010 when its `publish` does not name `named`, or with no `named`, names no registry or two.
pub(crate) fn registry(package: &str, publish: Option<&[String]>, named: Option<&str>) -> Result<String, Diagnostic> {
    let Some(publish) = publish else {
        return Ok(named.unwrap_or(super::CRATES_IO).to_owned());
    };
    match (named, publish) {
        (Some(named), _) if publish.iter().any(|known| known == named) => Ok(named.to_owned()),
        (Some(named), [_, ..]) => Err(Diagnostic::error(
            "SR4010",
            format!("`{package}` does not publish to `{named}`"),
        )
        .help(format!("add `\"{named}\"` to the `publish` of its `[package]`"))),
        (_, [registry]) => Ok(registry.clone()),
        (_, []) => Err(Diagnostic::error(
            "SR4010",
            format!("`{package}` has no `publish`, so no registry takes it"),
        )
        .help("add `publish = [\"crates-io\"]` to its `[package]`")),
        (None, _) => Err(Diagnostic::error(
            "SR4010",
            format!(
                "`{package}` publishes to {} registries, and the command names none",
                publish.len()
            ),
        )
        .help("name one of them with `--registry`")),
    }
}

impl Query for Packaged {
    const NAME: &'static str = "Packaged";
    type Key = (
        Root,
        (String, Option<String>, Listings),
        (Request, PathBuf, (bool, u32, Unraised)),
    );
    type Value = Archive;

    async fn compute(
        cx: &mut Cx<'_>,
        (root, (name, named, listings), (request, store, (kept, _format, written))): &Self::Key,
    ) -> Result<Archive, Failure> {
        let (package, domain) = member(cx, root, name).await?;
        let version = package.version.as_deref().map(ToString::to_string).unwrap_or_default();
        let publish = package.publish.as_deref();
        let registry = registry(name, publish, named.as_deref()).map_err(|error| vec![error])?;
        let real = project::real(cx, root).await?;
        let dir = slashed(&package.dir);
        let facts = cx.get::<view::Facts>(root).await?;
        let view = view::read::read(&facts).ok_or_else(|| {
            vec![Diagnostic::error(
                "SR9001",
                "internal error: the resolved view does not read",
            )]
        })?;
        // Each other package below the directory is no part of it. A fuzz domain also names the package itself by its path.
        let outline = cx.get::<Load>(root).await?;
        let paths = (view.packages.iter())
            .filter(|other| !other.member && !other.tree)
            .map(|other| other.dir.clone());
        let others: Vec<String> = (outline.packages.iter().map(slashed).chain(paths))
            .filter(|other| *other != dir)
            .filter_map(|other| below(&dir, &other).map(str::to_owned))
            .collect();
        let errors: Vec<Diagnostic> = (reads(cx, (root, name, request, store)).await?.iter())
            .filter(|(path, _)| {
                let inside = below(&dir, path);
                inside.is_none_or(|inside| others.iter().any(|other| below(other, inside).is_some()))
            })
            .map(|(path, action)| outside(name, path, action))
            .collect();
        if !errors.is_empty() {
            return Err(errors);
        }
        let selection = cx.get::<Files>(&(root.clone(), name.clone())).await?;
        let files = &selection.files;
        let contains = |path: &str| files.binary_search_by(|(known, ..)| known.as_str().cmp(path)).is_ok();
        let (readme, license) = (selection.readme.as_deref(), selection.license.as_deref());
        let (replayed, raising, Published { manifest, lock: locked }) = match async {
            let replayed = cx.get::<crate::resolve::Replayed>(&(root.clone(), domain)).await?;
            // A requirement rises to a version of the lock. So one that stays as written takes a lock with no version of
            // its package.
            let raising = (written.iter().find(|(member, _)| member == name)).map(|(_, written)| {
                let mut lock = (*replayed).clone();
                (lock.packages).retain(|held| !written.iter().any(|name| name == name_of(&held.identity)));
                lock
            });
            let lock = raising.as_ref().unwrap_or(&replayed);
            // The record of each member of `Cargo.lock` has the checksum that the index of its registry lists for its
            // version, which a consumer downloads, else the checksum of the staged archive of the member.
            let mut checksums = Vec::new();
            if (package.crates.iter())
                .any(|krate| krate.kind == CrateKind::Bin && contains(cx.names().read().text(krate.path)))
            {
                for member in view::cargo::lock_members(&view, name, &registry) {
                    let key = (
                        root.clone(),
                        (member, named.clone(), listings.clone()),
                        (request.clone(), store.clone(), (*kept, *_format, written.clone())),
                    );
                    let archive = cx.get::<Self>(&key).await?;
                    let checksum = listed(listings, (&registry, &archive.name, &archive.version))
                        .unwrap_or_else(|| archive.sha256.hex().digits(64).to_owned());
                    checksums.push((archive.name.clone(), archive.version.clone(), checksum));
                }
            }
            let form = (name.as_str(), registry.as_str());
            if *kept {
                let file = joined(&dir, crate::MANIFEST);
                let text = cx.read(&real.join(&file)).await?;
                let text = text.map_or_else(String::new, |bytes| String::from_utf8_lossy(&bytes).into_owned());
                let refused = view::cargo::refused(&view, form, (&file, &text));
                if !refused.is_empty() {
                    return Err(refused);
                }
            }
            let profile =
                |locked: &[&str]| view::cargo::export::program_profile((&view, cx.names(), &outline.settings), locked);
            let files = (contains, readme, license);
            let published = view::cargo::published(&view, lock, form, files, (&checksums, profile))?;
            Ok((replayed, raising, published))
        }
        .await
        {
            Ok(published) => published,
            Err(error) => {
                // An unreadable file precedes an error of the published manifest or its dependencies.
                for (path, source, _) in files {
                    source_file(cx, (name, &real), path, source).await?;
                }
                return Err(error);
            }
        };
        let lock = raising.as_ref().unwrap_or(&replayed);
        enum Body {
            File(String, Reason),
            Generated(String),
        }
        let mut generated = [
            (COMMIT, vcs_info(&selection)),
            ("Cargo.lock", locked),
            ("Cargo.toml", Some(manifest)),
        ]
        .into_iter()
        .filter_map(|(path, text)| Some((path.to_owned(), Body::Generated(text?))))
        .peekable();
        let mut entries = Vec::with_capacity(files.len() + 3);
        let mut files = (files.iter().cloned())
            .map(|(path, source, reason)| (path, Body::File(source, reason)))
            .peekable();
        let inputs = std::iter::from_fn(|| {
            generated
                .next_if(|(path, _)| files.peek().is_none_or(|(next, _)| path < next))
                .or_else(|| files.next())
        });
        let store = Store::new(store.clone());
        let lent = cx.lent::<Report>().and_then(|report| report.operation.clone());
        let owns = *kept && lent.is_none();
        let shared = lent.unwrap_or_else(|| Arc::new(Shared::new(store.clone())));
        let result = async {
            let (temporary, file) = if *kept {
                let begun = Arc::clone(&shared);
                let (path, file) = cx
                    .runtime()
                    .blocking(0, move || {
                        let path = begun.operation()?.file("blob");
                        File::create(&path).map(|file| (path, file))
                    })
                    .await
                    .map_err(store_failure)?;
                (Some(path), Some(file))
            } else {
                (None, None)
            };
            let output = Compressed {
                file,
                ..Compressed::default()
            };
            let mut writer = tar::Writer::to(&format!("{name}-{version}"), gzip::Writer::new(output));
            let metadata = |text: Option<(&str, &str)>| {
                view::cargo::publish_metadata(&view, lock, (name, &registry), (text, license))
            };
            let mut published = None;
            let mut refused = None;
            for (path, body) in inputs {
                let (contents, source, reason, digest, executable) = match body {
                    Body::File(source, reason) => {
                        let (bytes, digest, executable) = source_file(cx, (name, &real), &path, &source).await?;
                        (Contents::File(bytes), Some(source), reason, digest, executable)
                    }
                    Body::Generated(text) => {
                        let digest = B3::of(text.as_bytes());
                        (Contents::Text(text), None, Reason::Generated, digest, false)
                    }
                };
                // A later unreadable source precedes a tar refusal. Remember the first refusal in path order.
                if refused.is_some() {
                    continue;
                }
                let size = contents.bytes().len() as u64;
                if readme == Some(path.as_str()) {
                    published = Some(metadata(Some((&path, &String::from_utf8_lossy(contents.bytes())))));
                }
                let (next, path, written) = cx
                    .runtime()
                    .compute(move || {
                        let result = writer.file(&path, executable, contents.bytes());
                        (writer, path, result)
                    })
                    .await;
                writer = next;
                if let Err(error) = written {
                    refused = Some(unholdable(name, &path, error.rule));
                    continue;
                }
                entries.push(Entry {
                    path,
                    source,
                    reason,
                    digest,
                    size,
                    executable,
                });
            }
            if let Some(error) = refused {
                return Err(vec![error]);
            }
            let (output, tar) = cx
                .runtime()
                .compute(move || writer.finish().finish())
                .await
                .map_err(store_failure)?;
            let Compressed {
                file,
                hash,
                sha256,
                length,
            } = output;
            drop(file);
            let declared: u64 = entries.iter().map(|entry| entry.size).sum();
            unpacks(name, declared, length).map_err(|error| vec![error])?;
            let (blob, sha256) = (hash.digest(), sha256.digest());
            let line = view::cargo::line(&view, lock, (name, &registry), sha256.hex().digits(64));
            let raised = view::cargo::raised(&view, lock, (name, &registry));
            let metadata = published.unwrap_or_else(|| metadata(None));
            if let Some(temporary) = temporary {
                let published = store
                    .put_blob(cx.runtime(), temporary, blob, length)
                    .await
                    .map_err(store_failure)?;
                shared.keep(vec![published.clone()]);
                // A removed store blob makes the query compute the archive again.
                cx.get::<PathKind>(&published).await?;
            }
            Ok(Archive {
                name: name.clone(),
                version,
                registry,
                blob,
                sha256,
                length,
                tar,
                entries,
                line,
                metadata,
                raised,
            })
        }
        .await;
        if owns && let Err(error) = cx.runtime().blocking(0, move || shared.end(Vec::new())).await {
            let mut errors = result.err().unwrap_or_default();
            errors.push(error);
            return Err(errors);
        }
        result
    }
}

/// Whether the unpack of each consumer takes an archive of `length` bytes whose entries declare `declared` bytes,
/// so a package never fails its own unpack.
///
/// # Errors
///
/// SR4012 for the archive of `name` when the entries declare more bytes than the bound of the unpack.
fn unpacks(name: &str, declared: u64, length: u64) -> Result<(), Diagnostic> {
    let bound = super::archive::bound(Some(length));
    match declared > bound {
        true => Err(Diagnostic::error(
            "SR4012",
            format!("the files of `{name}` hold {declared} bytes, more than the unpack of its archive takes"),
        )
        .note(format!(
            "the unpack of an archive of {length} bytes takes at most {bound} bytes"
        ))),
        false => Ok(()),
    }
}

/// The member of `root` with the name `name`, and its domain. SR4003 when no member has it.
async fn member(cx: &mut Cx<'_>, root: &Root, name: &str) -> Result<(Value<project::Package>, usize), Failure> {
    let outline = cx.get::<Load>(root).await?;
    for (dir, &domain) in outline.packages.iter().zip(&outline.package_domains) {
        let package = cx.get::<Resolve>(&(root.clone(), dir.to_path_buf())).await?;
        if cx.names().read().text(package.name) == name {
            return Ok((package, domain));
        }
    }
    let message = format!("no member is named `{name}`");
    Err(vec![Diagnostic::error("SR4003", message)])
}

/// The text of [`COMMIT`]: the commit, whether a file of the archive differs from it, and the directory of the package
/// from the top of its repository. `None` when no commit names the archive.
fn vcs_info(selection: &files::Selection) -> Option<String> {
    let (commit, path) = selection.commit.as_ref()?;
    let dirty = match selection.uncommitted.is_empty() {
        true => "",
        false => ",\n    \"dirty\": true",
    };
    let mut text = json::Writer::new();
    text.string(path);
    let path = text.finish();
    Some(format!(
        "{{\n  \"git\": {{\n    \"sha1\": \"{commit}\"{dirty}\n  }},\n  \"path_in_vcs\": {path}\n}}"
    ))
}

/// The contents and recorded identity of one selected file. The input cache releases these bytes to their last reader.
async fn source_file(
    cx: &mut Cx<'_>,
    (name, root): (&str, &Path),
    path: &str,
    source: &str,
) -> Result<(Arc<crate::sys::rt::Bytes>, B3, bool), Failure> {
    let file = root.join(source);
    let (digest, bytes) = (cx.take_hashed(&file).await?).ok_or_else(|| vec![unholdable(name, path, "is no file")])?;
    Ok((bytes, digest, *cx.get::<Executable>(&file).await?))
}

/// The checksum in hex that the index of `registry` lists for the version `version` of `name`, from `listings`. `None`
/// when the index does not list the version.
fn listed(listings: &Listings, (registry, name, version): (&str, &str, &str)) -> Option<String> {
    (listings.iter())
        .filter(|(at, member, _)| at == registry && member == name)
        .flat_map(|(.., versions)| versions)
        .find(|(known, ..)| known == version)
        .map(|(_, checksum, _)| checksum.clone())
}

/// Each file below the root that an action of the package `name` read in the check, with the action, from the record
/// of its result: a compile, or a run of its build script. A run with no record names none.
async fn reads(
    cx: &mut Cx<'_>,
    (root, name, request, store): (&Root, &str, &Request, &PathBuf),
) -> Result<Vec<(String, String)>, Failure> {
    let key = (root.clone(), request.clone(), (Mode::Check, store.clone()));
    let outcome = cx.get::<Built>(&key).await?;
    let units = cx.get::<Plan>(&Plan::key(root, request, Mode::Check)).await?;
    let lowering = cx.get::<Lowered>(&(root.clone(), request.clone(), Mode::Check)).await?;
    let mut actions = Vec::new();
    {
        let names = cx.names().read();
        for (index, done) in outcome.actions.iter().enumerate() {
            let Some(done) = done else {
                continue;
            };
            let (unit, run) = lowering.unit(index);
            let u = &units.units[unit];
            if !u.member() || names.text(u.package) != name {
                continue;
            }
            let action = match (run, u.kind) {
                (true, _) => format!("the run of the build script of `{name}`"),
                (false, CrateKind::Build) => format!("the compile of the build script of `{name}`"),
                (false, kind) => format!("the compile of the {} `{}`", kind.as_str(), names.text(u.krate)),
            };
            let clippy = !run && lowering.runs_clippy(unit);
            actions.push(((done.invocation, done.observed), action, clippy));
        }
    }
    let (held, workspace) = (Store::new(store.clone()), crate::store::workspace(&root.dir));
    let read = move || {
        let mut reads = Vec::new();
        for (digests, action, clippy) in actions {
            let Some(recorded) = crate::exec::recorded(&held, digests, &workspace) else {
                continue;
            };
            for (path, look, _) in recorded.observed.paths {
                // A directive names a path from the package, such as `app/../shared/x.txt`. One above the root is
                // outside it, as an absolute one is.
                let path = slashed(&normal(Path::new(&path)));
                if matches!(look, Look::Content | Look::Tree | Look::Entries)
                    // The root Clippy configuration controls the check, not the consumer build.
                    && !(clippy && project::CLIPPY.names.contains(&path.as_str()))
                    && !Path::new(&path).is_absolute()
                    && !path.starts_with("..")
                {
                    reads.push((path, action.clone()));
                }
            }
        }
        reads
    };
    Ok(cx.runtime().blocking(0, read).await)
}

/// Input bytes that the compression worker owns until it finishes the file.
enum Contents {
    File(Arc<crate::sys::rt::Bytes>),
    Text(String),
}

impl Contents {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::File(bytes) => bytes,
            Self::Text(text) => text.as_bytes(),
        }
    }
}

/// Each compressed byte feeds both archive digests and, for a kept archive, the operation's private file.
#[derive(Default)]
struct Compressed {
    file: Option<File>,
    hash: B3Stream,
    sha256: Sha256Stream,
    length: u64,
}

impl Write for Compressed {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(file) = &mut self.file {
            file.write_all(bytes)?;
        }
        self.hash.update(bytes);
        self.sha256.update(bytes);
        self.length += bytes.len() as u64;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.as_mut().map_or(Ok(()), Write::flush)
    }
}

fn store_failure(error: io::Error) -> Failure {
    vec![crate::exec::store_error(&error)]
}

/// The part of `path` below the directory `dir`, both relative to the root with `/`. `None` when `path` is not below
/// `dir`. Each path is below the root, `""`.
fn below<'p>(dir: &str, path: &'p str) -> Option<&'p str> {
    match dir {
        "" => Some(path),
        dir => path.strip_prefix(dir)?.strip_prefix('/'),
    }
}

/// `path` below the directory `dir`, relative to the root with `/`.
fn joined(dir: &str, path: &str) -> String {
    match dir {
        "" => path.to_owned(),
        dir => format!("{dir}/{path}"),
    }
}

/// SR4012: an action of the package `name` read `path`, a file of the root outside the package.
fn outside(name: &str, path: &str, action: &str) -> Diagnostic {
    Diagnostic::error(
        "SR4012",
        format!("{action} read `{path}`, which is outside the package `{name}`"),
    )
    .note("a consumer builds the package from its archive alone, which holds only the files of its directory")
    .help("move the file into the package, or stop the read")
}

/// SR4012: the archive of `name` cannot hold the file `path`, by the rule `rule`.
fn unholdable(name: &str, path: &str, rule: &str) -> Diagnostic {
    Diagnostic::error(
        "SR4012",
        format!("the archive of `{name}` cannot hold `{path}`: it {rule}"),
    )
}

persist!(Archive {
    name,
    version,
    registry,
    blob,
    sha256,
    length,
    tar,
    entries,
    line,
    metadata,
    raised
});

persist!(Raised {
    registry,
    package,
    written,
    tested
});

persist!(Entry {
    path,
    source,
    reason,
    digest,
    size,
    executable
});

impl Persist for Reason {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        e.u8(*self as u8);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Self::ALL.get(usize::from(d.u8()?)).copied()
    }
}

#[cfg(test)]
mod tests;
