//! The archive of a package: the files that its crates and its build read, its published `Cargo.toml`
//! and `Cargo.lock`, the tar of them, and the gzip member, as a blob of the store.

use std::{
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use super::Listed;
use crate::{
    diagnostic::Diagnostic,
    digest::{self, B3, B3Stream, Sha256, Sha256Stream},
    engine::{
        Cx, Failure, Query,
        inputs::{DirEntries, Executable, PathKind, RealPath, followed},
    },
    exec::{Built, Report, Shared},
    format::{
        gzip,
        state::{Decoder, Persist, Writer, persist},
        tar,
    },
    plan::{Lowered, Plan, Request},
    project::{self, CrateKind, Load, Resolve, Root, glob},
    store::{Backend as _, Look, Store},
    sys::fs::{EntryKind, normal, slashed},
    toolchain::Mode,
    view::{self, cargo::Published},
};

/// The format of an archive of subrosa. A change of a rule of its tar, its gzip member, or its
/// deflate stream is format 2.
pub(crate) const FORMAT: u8 = 2;

/// The archive of a member, keyed by the root, its name with the registry that the command names and the [`Listings`] of
/// the command, the check plan of the command (step 1), the store, and whether the store keeps its blob. `--list` keeps
/// none.
#[derive(Debug)]
pub(crate) struct Packaged;

/// What the index of a registry lists now for each member of a published `Cargo.lock`: the registry, the
/// name of the member, and its versions in the index. `sr package` reads them past each cache.
pub(crate) type Listings = Vec<(String, String, Listed)>;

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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The top entry of the root file of a crate.
    Crate,
    /// The top entry of a file that an action of the check read.
    Read,
    /// The readme of the package.
    Readme,
    /// The file of `license-file`, or a license text at the top of the package directory.
    License,
    /// An entry that `include` matches.
    Include,
    /// A file that subrosa generates: `Cargo.toml` and `Cargo.lock`.
    Generated,
}

impl Reason {
    /// The name of the rule, as the `file` record gives it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Crate => "crate",
            Self::Read => "read",
            Self::Readme => "readme",
            Self::License => "license",
            Self::Include => "include",
            Self::Generated => "generated",
        }
    }
}

/// Whether `text` is a pattern of `include` or `exclude`: a path from the package
/// directory with `/`, which can start with `/`, where `*` matches any run of the characters of one name. No `**`, `!`,
/// `?`, `[`, `]`, `\`, `.`, `..`, or empty name.
pub(crate) fn pattern(text: &str) -> bool {
    let names = text.strip_prefix('/').unwrap_or(text);
    !text.contains(['!', '?', '[', ']', '\\'])
        && names
            .split('/')
            .all(|name| !matches!(name, "" | "." | "..") && !name.contains("**"))
}

/// Whether the pattern `pattern` takes the entry `path`, relative to the package directory with `/`, or a directory
/// above it. A pattern with a `/` matches from the package directory, and one with none matches a name at any depth.
fn takes(pattern: &str, path: &str) -> bool {
    let mut names = path.split('/');
    match pattern
        .strip_prefix('/')
        .or_else(|| pattern.contains('/').then_some(pattern))
    {
        Some(anchored) => anchored
            .split('/')
            .all(|part| names.next().is_some_and(|name| glob(part, name))),
        None => names.any(|name| glob(pattern, name)),
    }
}

/// Whether `name`, an entry at the top of the directory of a package, is a license text: its name starts with
/// `LICENSE`, `LICENCE`, `COPYING`, `COPYRIGHT`, `NOTICE`, or `UNLICENSE`, in any case. A license such as MIT or
/// Apache-2.0 asks each copy of the code to carry its text, so the archive holds it, as `cargo package` packs it.
fn license_text(name: &str) -> bool {
    ["LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE"]
        .into_iter()
        .any(|start| {
            name.as_bytes()
                .get(..start.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(start.as_bytes()))
        })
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
        (Request, PathBuf, (bool, u32)),
    );
    type Value = Archive;

    async fn compute(
        cx: &mut Cx<'_>,
        (root, (name, named, listings), (request, store, (kept, _format))): &Self::Key,
    ) -> Result<Archive, Failure> {
        let outline = cx.get::<Load>(root).await?;
        let mut found = None;
        let mut dirs = Vec::with_capacity(outline.packages.len());
        for (at, dir) in outline.packages.iter().enumerate() {
            let package = cx.get::<Resolve>(&(root.clone(), dir.to_path_buf())).await?;
            if cx.names().read().text(package.name) == name {
                found = Some((package, outline.package_domains.get(at).copied().unwrap_or(0)));
            }
            dirs.push(slashed(dir));
        }
        let Some((package, domain)) = found else {
            return Err(vec![Diagnostic::error(
                "SR4003",
                format!("no member is named `{name}`"),
            )]);
        };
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
        // Each other member and each path package of the view, relative to the package, is no part of it.
        let others: Vec<String> = (dirs.iter().filter(|other| **other != dir).cloned())
            .chain(
                (view.packages.iter())
                    .filter(|other| !other.member && !other.tree)
                    .map(|other| other.dir.clone()),
            )
            .filter_map(|other| below(&dir, &other).map(str::to_owned))
            .collect();
        let reads = reads(cx, (root, name, request, store)).await?;
        let mut tops: Vec<(String, Reason)> = Vec::new();
        let mut add = |top: &str, reason| {
            if !top.is_empty() && !tops.iter().any(|(known, _)| known == top) {
                tops.push((top.to_owned(), reason));
            }
        };
        let mut errors = Vec::new();
        {
            let names = cx.names().read();
            for krate in &package.crates {
                add(first(names.text(krate.path)), Reason::Crate);
            }
        }
        for (path, action) in &reads {
            match below(&dir, path) {
                Some(inside) if !others.iter().any(|other| below(other, inside).is_some()) => {
                    add(first(inside), Reason::Read)
                }
                _ => errors.push(outside(name, path, action)),
            }
        }
        // The readme and the license file, relative to the root. One outside the package goes to the top of the archive
        // under its file name.
        let mut lifted = Vec::new();
        let docs = [
            (&package.readme, Reason::Readme),
            (&package.license_file, Reason::License),
        ];
        let docs = docs.map(|(path, reason)| {
            (
                path.as_deref().map(|path| slashed(&normal(&package.dir.join(path)))),
                reason,
            )
        });
        for (path, reason) in &docs {
            let Some(path) = path else {
                continue;
            };
            match below(&dir, path) {
                _ if Path::new(path).is_absolute() || path.starts_with("..") => {
                    errors.push(unholdable(name, path, "is outside the root of the workspace"));
                }
                Some(inside) => add(first(inside), *reason),
                None if path.split('/').any(|part| part.starts_with('.')) => {
                    errors.push(unholdable(name, path, "is a hidden file of the workspace"));
                }
                None => lifted.push((
                    path.rsplit('/').next().unwrap_or(path).to_owned(),
                    path.clone(),
                    *reason,
                )),
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        let base = real.join(&package.dir);
        let selection = (&package.include[..], &package.exclude[..]);
        let declared = docs.each_ref().map(|(path, reason)| {
            path.as_deref()
                .and_then(|path| below(&dir, path))
                .map(|inside| (inside, *reason))
        });
        let walked = walk(cx, (&base, selection), &tops, &others, &declared).await?;
        let mut files: Vec<(String, String, Reason)> = (walked.into_iter())
            .map(|(path, reason)| {
                let source = joined(&dir, &path);
                (path, source, reason)
            })
            .collect();
        for (path, source, reason) in lifted {
            if files.iter().any(|(known, ..)| *known == path) {
                let rule = format!(
                    "is a file of the package, and its {} `{source}` takes that name",
                    reason.as_str()
                );
                return Err(vec![unholdable(name, &path, &rule)]);
            }
            files.push((path, source, reason));
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
        linked(cx, (name, &real), &files).await?;
        let contains = |path: &str| files.binary_search_by(|(known, ..)| known.as_str().cmp(path)).is_ok();
        let places = docs.each_ref().map(|(source, _)| {
            let source = source.as_deref()?;
            files
                .iter()
                .find(|(_, known, _)| known == source)
                .map(|(path, ..)| path.clone())
        });
        let [readme, license] = places.each_ref().map(Option::as_deref);
        let (lock, Published { manifest, lock: locked }) = match async {
            let lock = cx.get::<crate::resolve::Replayed>(&(root.clone(), domain)).await?;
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
                        (request.clone(), store.clone(), (*kept, *_format)),
                    );
                    let archive = cx.get::<Self>(&key).await?;
                    let checksum = listed(listings, (&registry, &archive.name, &archive.version))
                        .unwrap_or_else(|| archive.sha256.hex().digits(64).to_owned());
                    checksums.push((archive.name.clone(), archive.version.clone(), checksum));
                }
            }
            let file = joined(&dir, crate::MANIFEST);
            let text = cx.read(&real.join(&file)).await?;
            let text = text.map_or_else(String::new, |bytes| String::from_utf8_lossy(&bytes).into_owned());
            let form = (name.as_str(), registry.as_str(), (file.as_str(), text.as_str()));
            let published = view::cargo::published(&view, &lock, form, (contains, readme, license), &checksums)?;
            Ok((lock, published))
        }
        .await
        {
            Ok(published) => published,
            Err(error) => {
                // An unreadable file precedes an error of the published manifest or its dependencies.
                for (path, source, _) in &files {
                    source_file(cx, (name, &real), path, source).await?;
                }
                return Err(error);
            }
        };
        enum Body {
            File(String, Reason),
            Generated(String),
        }
        let mut entries = Vec::with_capacity(files.len() + 1 + usize::from(locked.is_some()));
        let mut files = files
            .into_iter()
            .map(|(path, source, reason)| (path, Body::File(source, reason)))
            .peekable();
        let mut generated = locked
            .map(|text| ("Cargo.lock".to_owned(), Body::Generated(text)))
            .into_iter()
            .chain([("Cargo.toml".to_owned(), Body::Generated(manifest))])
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
                view::cargo::publish_metadata(&view, &lock, (name, &registry), (text, license))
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
            let line = view::cargo::line(&view, &lock, (name, &registry), sha256.hex().digits(64));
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

/// Select the files of a package. With `include`, take its matches and the declared readme and license file.
/// Otherwise take the top entries that the build needs and the license texts. Skip nested packages and cache directories.
/// Match paths as UTF-8 text. A selected path must be valid UTF-8.
///
/// # Errors
///
/// SR4012 for a selected link to a directory. SR5067 for a selected file whose path is not UTF-8, as Cargo refuses it.
/// The errors of a listing.
async fn walk(
    cx: &mut Cx<'_>,
    (base, (include, exclude)): (&Path, (&[String], &[String])),
    tops: &[(String, Reason)],
    others: &[String],
    declared: &[Option<(&str, Reason)>],
) -> Result<Vec<(String, Reason)>, Failure> {
    let real = cx.get::<RealPath>(&base.to_path_buf()).await?;
    let real = real.as_deref().unwrap_or(base);
    let implicit = include.is_empty();
    let mut files = Vec::new();
    let mut pending = vec![(PathBuf::new(), None)];
    while let Some((dir, inherited)) = pending.pop() {
        let root = dir.as_os_str().is_empty();
        let path = base.join(&dir);
        if !root
            && cx
                .get::<RealPath>(&path)
                .await?
                .as_deref()
                .is_some_and(|at| at != real.join(&dir))
        {
            if inherited.is_none() {
                continue;
            }
            return Err(vec![
                Diagnostic::error("SR4012", format!("`{}` is a link to a directory", slashed(&dir)))
                    .help("a package holds no link to a directory: copy the directory, or leave it out"),
            ]);
        }
        let entries = cx.get::<DirEntries>(&path).await?;
        if !root
            && entries.iter().flatten().any(|entry| {
                entry.kind != EntryKind::Dir
                    && ["CACHEDIR.TAG", "Cargo.toml", crate::MANIFEST]
                        .iter()
                        .any(|name| entry.name == *name)
            })
        {
            continue;
        }
        for entry in entries.iter().flatten() {
            let child = dir.join(entry.name);
            let text = slashed(&child);
            if entry.name.to_string_lossy().starts_with('.')
                || matches!(
                    text.as_str(),
                    crate::MANIFEST | crate::LOCK | "Cargo.toml" | "Cargo.lock"
                )
                || others.contains(&text)
                || exclude.iter().any(|pattern| takes(pattern, &text))
            {
                continue;
            }
            let reason = inherited.or_else(|| {
                if implicit {
                    return tops
                        .iter()
                        .find(|(top, _)| root && *top == text)
                        .map(|(_, reason)| *reason)
                        .or_else(|| (root && license_text(&text)).then_some(Reason::License));
                }
                declared
                    .iter()
                    .flatten()
                    .find(|(path, _)| *path == text)
                    .map(|(_, reason)| *reason)
                    .or_else(|| {
                        include
                            .iter()
                            .any(|pattern| takes(pattern, &text))
                            .then_some(Reason::Include)
                    })
            });
            match (followed(cx, &path, entry).await?, reason) {
                (EntryKind::File, Some(reason)) => {
                    if child.to_str().is_none() {
                        let error =
                            crate::project::not_utf8(&child, "a registry archive holds each path as UTF-8 text");
                        return Err(vec![error.help("or leave it out with `exclude`")]);
                    }
                    files.push((text, reason));
                }
                (EntryKind::Dir, _) if reason.is_some() || !implicit => pending.push((child, reason)),
                _ => {}
            }
        }
    }
    Ok(files)
}

/// Checks each link of `files` of the package `name`: each with its path in the archive and its file, relative to the
/// root at the real path `root`. A link counts as the file that it names, below the root.
///
/// # Errors
///
/// SR4012 for a link to a file outside the root, or to a hidden file of the root.
async fn linked(
    cx: &mut Cx<'_>,
    (name, root): (&str, &Path),
    files: &[(String, String, Reason)],
) -> Result<(), Failure> {
    for (path, source, _) in files {
        let target = cx.get::<RealPath>(&root.join(source)).await?;
        let Some(target) = target.as_deref() else {
            continue;
        };
        // The archive holds the bytes of the target as a file of its own. A target outside the root, or a hidden one in
        // it, such as an `.env` file, holds bytes that no rule of the selection takes.
        let hidden = |below: &Path| below.iter().any(|part| part.as_encoded_bytes().starts_with(b"."));
        let why = match target.strip_prefix(root) {
            Err(_) => "which is outside the root of the workspace",
            Ok(below) if hidden(below) => "which is a hidden file of the workspace",
            Ok(_) => continue,
        };
        return Err(vec![
            Diagnostic::error(
                "SR4012",
                format!("`{path}` of `{name}` is a link to `{}`, {why}", target.display()),
            )
            .help("copy the file into the package, or remove the link"),
        ]);
    }
    Ok(())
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

fn first(path: &str) -> &str {
    path.split('/').next().unwrap_or(path)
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
    metadata
});

impl Persist for Entry {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        self.path.encode(e);
        self.source.encode(e);
        e.u8(self.reason as u8);
        self.digest.encode(e);
        self.size.encode(e);
        self.executable.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            path: Persist::decode(d)?,
            source: Persist::decode(d)?,
            reason: match d.u8()? {
                0 => Reason::Crate,
                1 => Reason::Read,
                2 => Reason::Readme,
                3 => Reason::License,
                4 => Reason::Include,
                5 => Reason::Generated,
                _ => return None,
            },
            digest: Persist::decode(d)?,
            size: Persist::decode(d)?,
            executable: Persist::decode(d)?,
        })
    }
}

#[cfg(test)]
mod tests;
