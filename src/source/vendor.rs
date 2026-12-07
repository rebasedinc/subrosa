//! The project vendor directory, at root `[vendor] dir`. Holds each lock's sources in fixture registry layout.
//! Its `config.json` uses relative archive `dl` paths. Package index files hold only locked versions.
//! Each archive matches its locked SHA-256. A registry other than crates.io keeps the same layout in
//! `registries/<name>/`. A build reads each tree that the store lacks from it, never from the network (`Trees`).
//!
//! `sr vendor` writes the directory again in place. Files satisfying lock requirements remain, so a second run
//! fetches nothing. Removes layout files that no lock needs.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::{Credentials, Location, Origins, Tree, archive, git, sparse, tree};
use crate::{
    diagnostic::Diagnostic,
    digest::Sha256,
    engine::{Cx, Failure, Query, inputs::Drift},
    format::{index, semver::Version},
    project::{Load, Root},
    store::Store,
    sys::{
        net::client::{Class, Method, Net},
        rt,
    },
    vcs::{self, Reference, Revision},
};

/// The directory of the sources of each lock when the root declares no `[vendor] dir`.
pub(crate) const DIR: &str = "vendor";

/// The help of each diagnostic of a source that the vendor directory lacks.
pub(crate) const HELP: &str = "run `sr vendor` to write the source of each package of each lock";

/// The `dl` of each layout: each archive is a file of `crates/`.
const DL: &str = "crates/{crate}-{version}.crate";

/// The files of the layout of each registry, by the path of each in the layout.
type Layouts = BTreeMap<String, BTreeMap<PathBuf, File>>;

/// The layout of the registry `registry` in the vendor directory `dir`: `dir` for crates.io, else
/// `registries/<name>/`. Each directory of the index of crates.io has a name of one or two bytes, so `crates` and
/// `registries` take no path of it.
pub(crate) fn layout(dir: &Path, registry: &str) -> PathBuf {
    match registry {
        super::CRATES_IO => dir.to_path_buf(),
        name => dir.join("registries").join(name),
    }
}

/// The vendor directory of a root, keyed by the root: each registry source of each lock, as a plan reads each
/// lock. Its value counts the sources and the files that it fetched. It reads `Drift`, so each run writes the directory
/// again, because a user can change it.
#[derive(Debug)]
pub(crate) struct Vendored;

impl Query for Vendored {
    const NAME: &'static str = "Vendored";
    type Key = Root;
    type Value = (usize, usize);

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<(usize, usize), Failure> {
        let outline = cx.get::<Load>(root).await?;
        let real = crate::project::real(cx, root).await?;
        let out = real.join(outline.settings.vendor.as_deref().unwrap_or(DIR));
        cx.get::<Drift>(&out).await?;
        // The run writes the directory, which is no change of another writer.
        cx.wrote(&out)?;
        cx.wrote(&root.dir.join(outline.settings.vendor.as_deref().unwrap_or(DIR)))?;
        let crate::plan::Locked { trees, revisions } = crate::plan::locked(cx, root, &outline).await?;
        let runtime = cx.runtime();
        let Some(origins) = cx.lent::<Origins>() else {
            return Err(vec![unwritten(
                &out,
                &io::Error::other("subrosa runs with no client of the network"),
            )]);
        };
        let (net, credentials) = (Arc::clone(&origins.net), Arc::clone(&origins.credentials));
        let mut layouts = wanted(&trees);
        // crates.io uses the directory top. Its `config.json` identifies sr vendor directories even when no lock
        // contains crates.io packages.
        layouts.entry(super::CRATES_IO.to_owned()).or_default();
        let registries = &outline.settings.registries;
        let indexes: Vec<(String, Option<Location>)> = (layouts.keys())
            .map(|registry| (registry.clone(), origins.location(registries, registry)))
            .collect();
        let (prepared, names) = (out.clone(), layouts.keys().cloned().collect::<Vec<_>>());
        let ready = runtime.blocking(0, move || prepare(&prepared, &names)).await;
        ready.map_err(|error| vec![unwritten(&out, &error)])?;
        let mut fetches = Vec::new();
        for (registry, index) in indexes {
            let (at, files) = (
                layout(&out, &registry),
                layouts.get(&registry).cloned().unwrap_or_default(),
            );
            let lacks = runtime
                .blocking(0, move || lacking(&at, files))
                .await
                .map_err(|error| vec![unwritten(&layout(&out, &registry), &error)])?;
            if lacks.is_empty() {
                continue;
            }
            let given = given(runtime, (&net, &credentials), &registry, index).await;
            let given = Arc::new(given.map_err(|error| vec![error])?);
            for file in lacks {
                let (net, given, at) = (Arc::clone(&net), Arc::clone(&given), layout(&out, &registry));
                fetches.push(async move { fetch(runtime, &net, &given, &at, file).await });
            }
        }
        let mut fetched = fetches.len();
        let errors: Vec<Diagnostic> = (rt::all(fetches).await.into_iter()).filter_map(Result::err).collect();
        if !errors.is_empty() {
            return Err(errors);
        }
        // The tree of each git revision, which the store gives, and acquires when it lacks it. A revision
        // names its content, so a copy that the directory holds stays.
        let held = cx.store().map(Path::to_path_buf);
        let sources = (held.clone()).map(|store| git::Sources::new(net, store, std::env::vars_os().collect()));
        let store = held.map(Store::new);
        for (_, url, revision) in &revisions {
            let at = git_tree(&out, revision);
            let held = at.clone();
            if runtime.blocking(0, move || held.is_dir()).await {
                continue;
            }
            let (Some(store), Some(sources)) = (&store, &sources) else {
                return Err(vec![unwritten(
                    &out,
                    &io::Error::other("subrosa reads a git tree only from a store"),
                )]);
            };
            let origin = vcs::Origin::parse(url, vcs::Author::User).map_err(|error| vec![error])?;
            let tree = sources.acquire(runtime, &origin, &Reference::Revision(*revision)).await;
            let from = store.path(&tree.map_err(|error| vec![error])?.dir);
            let shown = at.clone();
            let exported = runtime.blocking(0, move || export(&from, &at)).await;
            exported.map_err(|error| vec![unwritten(&shown, &error)])?;
            fetched += 1;
        }
        let pruned = out.clone();
        let kept: Vec<String> = revisions.iter().map(|(.., revision)| revision.hex()).collect();
        let pruned = runtime.blocking(0, move || prune(&pruned, &layouts, &kept)).await;
        pruned.map_err(|error| vec![unwritten(&out, &error)])?;
        Ok((trees.len() + revisions.len(), fetched))
    }
}

/// The copy of the tree of the git revision `revision` in the vendor directory `dir`: `git/<revision>/`, by all the hex
/// digits of the revision.
pub(crate) fn git_tree(dir: &Path, revision: &Revision) -> PathBuf {
    dir.join("git").join(revision.hex())
}

/// Copies each file and link of the git tree `from` of the store into `to`, through a new directory beside it and one
/// rename. A file takes the mode of its owner, executable where the tree says so, not the read-only mode of the store.
fn export(from: &Path, to: &Path) -> io::Result<()> {
    let parent = to.parent().unwrap_or(to);
    fs::create_dir_all(parent)?;
    let name = to.file_name().unwrap_or_default().to_string_lossy();
    let temporary = parent.join(format!(".{name}.{}", std::process::id()));
    match fs::remove_dir_all(&temporary) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let copied = copy(from, &temporary).and_then(|()| fs::rename(&temporary, to));
    if copied.is_err() {
        // Keep the copy or rename error. A later export removes this temporary directory before it writes.
        drop(fs::remove_dir_all(&temporary));
    }
    copied
}

fn copy(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy(&source, &target)?;
        } else if kind.is_symlink() {
            let link = fs::read_link(&source)?;
            archive::symlink(&link.to_string_lossy(), &target)?;
        } else {
            io::copy(&mut fs::File::open(&source)?, &mut fs::File::create(&target)?)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if entry.metadata()?.permissions().mode() & 0o111 != 0 {
                    fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
                }
            }
        }
    }
    Ok(())
}

/// One file of a layout: the index file of a package, with its locked versions, or the archive of a tree.
#[derive(Clone, Debug)]
enum File {
    Index(String, Vec<Version>),
    Archive(Tree),
}

/// Where a registry gives each file that its layout lacks: its index, its `config.json`, and its token when it asks
/// for one.
struct Given {
    index: Location,
    config: index::Config,
    token: Option<String>,
}

/// The files of the layout of each registry of `trees`: the index file of each package, and the archive of each tree.
fn wanted(trees: &[Tree]) -> Layouts {
    let config = index::Config {
        dl: DL.to_owned(),
        api: None,
        auth_required: false,
    };
    let mut layouts = Layouts::new();
    for tree in trees {
        let files = layouts.entry(tree.registry.clone()).or_default();
        let archive = config.download(&tree.name, &tree.version, tree.checksum.hex().digits(64));
        files.insert(PathBuf::from(archive), File::Archive(tree.clone()));
        let entry = (files.entry(PathBuf::from(index::path(&tree.name))))
            .or_insert_with(|| File::Index(tree.name.clone(), Vec::new()));
        if let File::Index(_, versions) = entry {
            versions.push(tree.version.clone());
        }
    }
    layouts
}

/// Writes `layout`'s `config.json` and gives missing or mismatched entries from `files`. Index files must contain
/// exactly the locked version lines. Archives must match locked SHA-256 values.
fn lacking(layout: &Path, files: BTreeMap<PathBuf, File>) -> io::Result<Vec<(PathBuf, File)>> {
    let config = format!("{{\"dl\":\"{DL}\"}}\n");
    fs::create_dir_all(layout)?;
    write(&layout.join("config.json"), config.as_bytes())?;
    Ok(files
        .into_iter()
        .filter(|(path, file)| {
            let Ok(bytes) = fs::read(layout.join(path)) else {
                return true;
            };
            match file {
                File::Index(_, versions) => {
                    let mut held: Vec<Version> = lines(&bytes).filter_map(|(version, _)| version).collect();
                    let mut locked = versions.clone();
                    held.sort();
                    locked.sort();
                    held != locked
                }
                File::Archive(tree) => Sha256::of(&bytes) != tree.checksum,
            }
        })
        .collect())
}

/// The `config.json` of the index of `registry` at `index`, with the token of the registry when it asks for one.
///
/// # Errors
///
/// SR6006 means a registry lacks an index or a local index lacks readable `config.json`. URL `config.json` reads
/// retain their own errors.
async fn given(
    runtime: &rt::Context,
    (net, credentials): (&Net, &Credentials),
    registry: &str,
    index: Option<Location>,
) -> Result<Given, Diagnostic> {
    let unavailable = || {
        let message = format!("the metadata of the registry `{registry}` is not available on this machine");
        Diagnostic::error("SR6006", message)
    };
    match index {
        Some(Location::Url(base)) => {
            let (config, token) = sparse::configured(runtime, net, credentials, (registry, &base)).await?;
            Ok(Given {
                index: Location::Url(base),
                config,
                token,
            })
        }
        Some(Location::Dir(dir)) => {
            let config = tree::local(runtime, &dir).await.ok_or_else(unavailable)?;
            Ok(Given {
                index: Location::Dir(dir),
                config,
                token: None,
            })
        }
        None => Err(unavailable()),
    }
}

/// Fetches `file` at `path` of the layout `layout` from where `given` names it.
///
/// # Errors
///
/// SR7001 to SR7004 for a failed request, SR4008 for an archive whose SHA-256 differs from its lock, and SR4009 for a
/// write that failed.
async fn fetch(
    runtime: &rt::Context,
    net: &Net,
    given: &Given,
    layout: &Path,
    (path, file): (PathBuf, File),
) -> Result<(), Diagnostic> {
    let bytes = match &file {
        File::Index(name, versions) => {
            let read = match &given.index {
                Location::Url(base) => {
                    let url = format!("{base}/{}", index::path(name));
                    let mut fields = vec![("accept-encoding".to_owned(), "gzip".to_owned())];
                    fields.extend((given.token.iter()).map(|token| ("authorization".to_owned(), token.clone())));
                    match sparse::send(net, (Method::Get, &url, None), Class::Wait, fields).await? {
                        (200, _, body) => body,
                        (404 | 410 | 451, ..) => Vec::new(),
                        (status, ..) => return Err(sparse::answered(&url, status)),
                    }
                }
                Location::Dir(dir) => {
                    let at = dir.join(index::path(name));
                    runtime.blocking(0, move || fs::read(at).unwrap_or_default()).await
                }
            };
            let mut kept = Vec::with_capacity(read.len());
            for (version, line) in lines(&read) {
                if version.is_some_and(|version| versions.contains(&version)) {
                    kept.extend_from_slice(line);
                    kept.push(b'\n');
                }
            }
            kept
        }
        File::Archive(tree) => archived(runtime, net, given, tree).await?,
    };
    let at = layout.join(&path);
    let shown = at.clone();
    let written = runtime
        .blocking(bytes.len(), move || {
            fs::create_dir_all(at.parent().unwrap_or(&at))?;
            write(&at, &bytes)
        })
        .await;
    written.map_err(|error| unwritten(&shown, &error))
}

/// The bytes of the archive of `tree`, from where the `config.json` of `given` names it, which must have the SHA-256 of
/// its lock.
///
/// # Errors
///
/// SR7001 to SR7004 for a failed request, and SR4008 for an archive whose SHA-256 differs from its lock.
async fn archived(runtime: &rt::Context, net: &Net, given: &Given, tree: &Tree) -> Result<Vec<u8>, Diagnostic> {
    let local = match &given.index {
        Location::Dir(dir) => Some(dir.as_path()),
        Location::Url(_) => None,
    };
    let (source, shown) = tree::located(&given.config, local, tree);
    let refused = |why: archive::Refused| {
        Diagnostic::error(
            "SR4008",
            format!("the archive of `{} {}` is refused: {why}", tree.name, tree.version),
        )
        .note(format!("subrosa read it from `{shown}`, and wrote no file of it"))
    };
    let opened = archive::Body::open(net, &source, given.token.as_deref()).await;
    let mut body = opened.map_err(|failed| failed.diagnostic(&shown, refused))?;
    let mut bytes = Vec::new();
    while let Some(chunk) = (body.next(runtime).await).map_err(|failed| failed.diagnostic(&shown, refused))? {
        bytes.extend_from_slice(&chunk);
    }
    let actual = Sha256::of(&bytes);
    if actual != tree.checksum {
        return Err(refused(archive::Refused::Checksum {
            expected: tree.checksum,
            actual,
        }));
    }
    Ok(bytes)
}

/// Each line of the index file `bytes`, with its version when it reads.
fn lines(bytes: &[u8]) -> impl Iterator<Item = (Option<Version>, &[u8])> {
    (bytes.split(|&byte| byte == b'\n'))
        .filter(|line| !line.is_empty())
        .map(|line| (index::read(line).map(|record| record.vers), line))
}

/// Writes `bytes` to `path` in one rename.
fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let (dir, name) = (path.parent().unwrap_or(path), path.file_name().unwrap_or_default());
    crate::sys::fs::write_whole(dir, &name.to_string_lossy(), bytes)
}

/// Makes `out` ready for the layouts of `registries`. It holds a vendor directory of subrosa (a `config.json`), the vendor
/// directory of Cargo (a `.cargo-checksum.json` in each directory), or nothing. The directories of Cargo go, and so does
/// the layout of each registry that no lock names.
///
/// # Errors
///
/// `out` holds an entry that no vendor directory holds, which subrosa never removes, or a removal failed.
fn prepare(out: &Path, registries: &[String]) -> io::Result<()> {
    let entries: Vec<fs::DirEntry> = match fs::read_dir(out) {
        Ok(entries) => entries.collect::<io::Result<_>>()?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if out.join("config.json").is_file() {
        for entry in fs::read_dir(out.join("registries")).into_iter().flatten().flatten() {
            if !registries.iter().any(|name| **name == *entry.file_name()) {
                fs::remove_dir_all(entry.path())?;
            }
        }
        return Ok(());
    }
    let cargo = |entry: &fs::DirEntry| entry.path().join(".cargo-checksum.json").is_file();
    if let Some(foreign) = entries.iter().find(|entry| !cargo(entry)) {
        let message = format!(
            "it holds `{}`, which `sr vendor` does not write",
            foreign.file_name().to_string_lossy()
        );
        return Err(io::Error::other(message));
    }
    entries.iter().try_for_each(|entry| fs::remove_dir_all(entry.path()))
}

/// Removes files absent from each `kept` registry layout in `out`. Covers index directories with one- or two-byte
/// names and `crates/`. A directory that it leaves empty goes too, and so does each tree of `git/` whose revision
/// `revisions` does not name. Other files, such as a `.gitattributes`, stay.
fn prune(out: &Path, kept: &Layouts, revisions: &[String]) -> io::Result<()> {
    let git = out.join("git");
    match fs::read_dir(&git) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                if !revisions.iter().any(|hex| **hex == *entry.file_name()) {
                    fs::remove_dir_all(entry.path())?;
                }
            }
            remove_empty(&git)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    for (registry, files) in kept {
        let at = layout(out, registry);
        for entry in fs::read_dir(&at)? {
            let entry = entry?;
            let name = entry.file_name();
            let owned = name.len() <= 2 || name == "crates";
            if owned && entry.file_type()?.is_dir() {
                remove(&at, Path::new(&name), files)?;
            }
        }
    }
    Ok(())
}

/// Removes each file under `dir` of the layout `at` that `files` does not name, and `dir` when it ends empty.
fn remove(at: &Path, dir: &Path, files: &BTreeMap<PathBuf, File>) -> io::Result<()> {
    let directory = at.join(dir);
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        let path = dir.join(entry.file_name());
        match entry.file_type()?.is_dir() {
            true => remove(at, &path, files)?,
            false if !files.contains_key(&path) => fs::remove_file(entry.path())?,
            false => {}
        }
    }
    remove_empty(&directory)
}

/// Removes an empty, unused vendor directory. A peer can already have removed it.
fn remove_empty(path: &Path) -> io::Result<()> {
    match fs::remove_dir(path) {
        Err(error) if matches!(error.kind(), io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound) => Ok(()),
        result => result,
    }
}

/// SR4009: the vendor directory `out` cannot be written.
fn unwritten(out: &Path, error: &io::Error) -> Diagnostic {
    Diagnostic::error(
        "SR4009",
        format!("cannot write the vendor directory `{}`: {error}", out.display()),
    )
}
